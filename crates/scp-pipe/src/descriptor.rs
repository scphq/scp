#[cfg(test)]
mod tests;

type Check<T = ()> = Result<T, &'static str>;

const DACL_PRESENT: u16 = 4;
const SACL_PRESENT: u16 = 16;
const DACL_PROTECTED: u16 = 0x1000;
const SACL_PROTECTED: u16 = 0x2000;
const SELF_RELATIVE: u16 = 0x8000;
const HEADER: usize = 20;

const ALLOW: u8 = 0;
const DENY: u8 = 1;
const LABEL: u8 = 17;
const OICI: u8 = 3;
const INHERIT_ONLY: u8 = 8;
const INHERITED: u8 = 16;
const NO_WRITE_UP: u32 = 1;
const NW_NR_NX: u32 = 7;
const FULL: u32 = 0x1f01ff;

const NETWORK: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 2, 0, 0, 0];
const SYSTEM: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
const ADMINS: &[u8] = &[1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 32, 2, 0, 0];
const INSTALLER: &[u8] = &[
    1, 6, 0, 0, 0, 0, 0, 5, 80, 0, 0, 0, 181, 137, 251, 56, 25, 132, 194, 203, 92, 108, 35, 109,
    87, 0, 119, 110, 192, 2, 100, 135,
];
const MEDIUM: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 16, 0, 32, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Directory,
    File,
    Pipe,
}

#[derive(Clone, Copy)]
struct Ace<'a> {
    ty: u8,
    flags: u8,
    mask: u32,
    sid: &'a [u8],
}

struct Descriptor<'a> {
    control: u16,
    owner: &'a [u8],
    dacl: Vec<Ace<'a>>,
    sacl: Vec<Ace<'a>>,
}

pub(crate) fn valid_sid(bytes: &[u8]) -> bool {
    matches!(bytes, [1, n @ 1..=15, ..] if bytes.len() == 8 + 4 * usize::from(*n))
}

fn word(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn dword(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn acl(bytes: &[u8], labels: bool) -> Check<Vec<Ace<'_>>> {
    if bytes.len() < 8
        || !matches!(bytes[0], 2 | 4)
        || usize::from(word(&bytes[2..])) != bytes.len()
    {
        return Err("invalid ACL");
    }
    let mut rest = &bytes[8..];
    let mut entries = Vec::new();
    for _ in 0..word(&bytes[4..]) {
        let header = rest.get(..8).ok_or("short ACE")?;
        let size = usize::from(word(&header[2..]));
        if !size.is_multiple_of(4) {
            return Err("invalid ACE size");
        }
        let ty = header[0];
        if !matches!((labels, ty), (true, LABEL) | (false, ALLOW | DENY)) {
            return Err("unexpected ACE type");
        }
        let sid = rest.get(8..size).ok_or("invalid ACE size")?;
        if !valid_sid(sid) {
            return Err("invalid ACE SID");
        }
        entries.push(Ace {
            ty,
            flags: header[1],
            mask: dword(&header[4..]),
            sid,
        });
        rest = &rest[size..];
    }
    // AclSize includes unused capacity after AceCount entries.
    Ok(entries)
}

fn parse(bytes: &[u8]) -> Check<Descriptor<'_>> {
    if bytes.len() < HEADER || bytes[0] != 1 {
        return Err("invalid descriptor");
    }
    let control = word(&bytes[2..]);
    if control & SELF_RELATIVE == 0 {
        return Err("absolute descriptor");
    }
    if control & DACL_PRESENT == 0 {
        return Err("absent DACL");
    }
    if dword(&bytes[16..]) == 0 {
        return Err("null DACL");
    }
    if control & SACL_PRESENT == 0 && dword(&bytes[12..]) != 0 {
        return Err("unexpected SACL");
    }

    // Offsets can occur in any order. Each field must consume its entire span.
    let mut fields = [&[][..]; 4];
    let mut offsets = Vec::new();
    for (index, field) in bytes[4..HEADER].as_chunks::<4>().0.iter().enumerate() {
        let offset = dword(field) as usize;
        if offset != 0 {
            if offset < HEADER || offset >= bytes.len() || !offset.is_multiple_of(4) {
                return Err("invalid descriptor offset");
            }
            offsets.push((offset, index));
        }
    }
    offsets.sort_unstable();
    let mut end = bytes.len();
    for (start, index) in offsets.into_iter().rev() {
        if start == end {
            return Err("overlapping descriptor fields");
        }
        fields[index] = &bytes[start..end];
        end = start;
    }
    let [owner, group, sacl, dacl] = fields;
    if end != HEADER || !valid_sid(owner) || (!group.is_empty() && !valid_sid(group)) {
        return Err("invalid descriptor SID");
    }
    Ok(Descriptor {
        control,
        owner,
        dacl: acl(dacl, false)?,
        sacl: if sacl.is_empty() {
            Vec::new()
        } else {
            acl(sacl, true)?
        },
    })
}

fn file_rights(mask: u32) -> u32 {
    let mut rights = mask & 0x0fff_ffff;
    for (generic, specific) in [
        (0x8000_0000, 0x120089),
        (0x4000_0000, 0x120116),
        (0x2000_0000, 0x1200a0),
        (0x1000_0000, FULL),
    ] {
        if mask & generic != 0 {
            rights |= specific;
        }
    }
    rights
}

fn sid_text(sid: &[u8]) -> String {
    let authority = sid[2..8].iter().fold(0u64, |n, &b| (n << 8) | u64::from(b));
    let mut text = format!("S-1-{authority}");
    for part in sid[8..].as_chunks::<4>().0 {
        text.push('-');
        text.push_str(&dword(part).to_string());
    }
    text
}

pub(crate) fn ancestor(bytes: &[u8], user: &[u8]) -> Result<(), String> {
    let sd = parse(bytes)?;
    let trusted = |sid: &[u8]| [user, SYSTEM, ADMINS, INSTALLER].contains(&sid);
    if !trusted(sd.owner) {
        return Err("untrusted ancestor owner".into());
    }
    match sd.sacl.as_slice() {
        [] => {}
        [label] => {
            let level = crate::identity::integrity(label.sid).map_err(|_| "invalid label SID")?;
            if label.mask & !NW_NR_NX != 0 || label.flags & !0x1f != 0 {
                return Err("invalid mandatory label".into());
            }
            let weak = level < 0x2000 || label.mask & NO_WRITE_UP == 0;
            if label.flags & INHERIT_ONLY == 0 && weak {
                return Err("state directory cannot live under a low-integrity folder".into());
            }
        }
        _ => return Err("multiple mandatory labels".into()),
    }
    const REFUSED: [(u32, &str); 7] = [
        (2, "FILE_ADD_FILE"),
        (0x10, "FILE_WRITE_EA"),
        (0x40, "FILE_DELETE_CHILD"),
        (0x100, "FILE_WRITE_ATTRIBUTES"),
        (0x10000, "DELETE"),
        (0x40000, "WRITE_DAC"),
        (0x80000, "WRITE_OWNER"),
    ];
    for ace in sd.dacl {
        if ace.ty != ALLOW || ace.flags & INHERIT_ONLY != 0 || trusted(ace.sid) {
            continue;
        }
        let rights = file_rights(ace.mask);
        for (bit, name) in REFUSED {
            if rights & bit != 0 {
                return Err(format!("{} has {name}", sid_text(ace.sid)));
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Invalid(&'static str),
    Label(String),
}

impl From<&'static str> for Refusal {
    fn from(reason: &'static str) -> Self {
        Self::Invalid(reason)
    }
}

impl Kind {
    fn flags(self) -> u8 {
        if self == Self::Directory { OICI } else { 0 }
    }

    fn accepts(self, flags: u8) -> bool {
        flags == self.flags() || (self == Self::File && flags == INHERITED)
    }

    pub(crate) fn judge(self, bytes: &[u8], user: &[u8]) -> Result<(), Refusal> {
        let sd = parse(bytes)?;
        if sd.owner != user {
            return Err("wrong owner".into());
        }
        if self != Self::File && sd.control & DACL_PROTECTED == 0 {
            return Err("unprotected DACL".into());
        }
        let Some((deny, allows)) = sd.dacl.split_first() else {
            return Err("missing network deny".into());
        };
        if deny.ty != DENY || deny.sid != NETWORK {
            return Err("network deny must be first".into());
        }
        if !self.accepts(deny.flags) || file_rights(deny.mask) != FULL {
            return Err("incomplete network deny".into());
        }
        if self == Self::Pipe && allows.len() != 1 {
            return Err("unexpected pipe ACE count".into());
        }
        let mut granted = false;
        for ace in allows {
            if ace.ty != ALLOW || ace.flags & !0x1f != 0 {
                return Err("unexpected allow entry".into());
            }
            if ace.sid == user {
                if !self.accepts(ace.flags) {
                    return Err("unexpected allow entry".into());
                }
                if granted || file_rights(ace.mask) != FULL {
                    return Err("invalid owner grant".into());
                }
                granted = true;
            } else if self == Self::Pipe || (ace.sid != SYSTEM && ace.sid != ADMINS) {
                return Err("untrusted grant".into());
            }
        }
        if !granted {
            return Err("missing owner grant".into());
        }
        let [label] = sd.sacl.as_slice() else {
            let count = sd.sacl.len();
            return Err(Refusal::Label(format!("found {count} mandatory labels")));
        };
        if label.sid != MEDIUM || label.mask != NW_NR_NX || !self.accepts(label.flags) {
            return Err(Refusal::Label(format!(
                "wrong mandatory label {} mask {:#x} flags {:#x}",
                sid_text(label.sid),
                label.mask,
                label.flags
            )));
        }
        Ok(())
    }

    pub(crate) fn build(self, user: &[u8]) -> Check<Vec<u32>> {
        if !valid_sid(user) {
            return Err("invalid owner SID");
        }
        let flags = self.flags();
        let deny = Ace {
            ty: DENY,
            flags,
            mask: FULL,
            sid: NETWORK,
        };
        let allow = Ace {
            ty: ALLOW,
            sid: user,
            ..deny
        };
        let label = Ace {
            ty: LABEL,
            flags,
            mask: NW_NR_NX,
            sid: MEDIUM,
        };
        let bytes = encode(user, &[deny, allow], &[label]);
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect())
    }
}

fn encode(owner: &[u8], dacl: &[Ace<'_>], sacl: &[Ace<'_>]) -> Vec<u8> {
    let control = SELF_RELATIVE | DACL_PRESENT | DACL_PROTECTED | SACL_PRESENT | SACL_PROTECTED;
    let mut bytes = vec![1, 0];
    bytes.extend(control.to_le_bytes());
    bytes.extend((HEADER as u32).to_le_bytes());
    bytes.resize(HEADER, 0);
    bytes.extend(owner);
    for (offset, entries) in [(16, dacl), (12, sacl)] {
        let start = bytes.len();
        bytes[offset..offset + 4].copy_from_slice(&(start as u32).to_le_bytes());
        bytes.extend([2, 0, 0, 0]);
        bytes.extend((entries.len() as u16).to_le_bytes());
        bytes.extend([0, 0]);
        for ace in entries {
            bytes.extend([ace.ty, ace.flags]);
            bytes.extend(((8 + ace.sid.len()) as u16).to_le_bytes());
            bytes.extend(ace.mask.to_le_bytes());
            bytes.extend(ace.sid);
        }
        let size = (bytes.len() - start) as u16;
        bytes[start + 2..start + 4].copy_from_slice(&size.to_le_bytes());
    }
    bytes
}
