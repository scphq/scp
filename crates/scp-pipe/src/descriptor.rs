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
const NW_NR: u32 = 3;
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
    if !rest.is_empty() {
        return Err("trailing ACL bytes");
    }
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

pub(crate) fn ancestor(bytes: &[u8], user: &[u8]) -> Check {
    let sd = parse(bytes)?;
    let trusted = |sid: &[u8]| [user, SYSTEM, ADMINS, INSTALLER].contains(&sid);
    if !trusted(sd.owner) {
        return Err("untrusted ancestor owner");
    }
    // DELETE, WRITE_DAC, WRITE_OWNER, DELETE_CHILD, WRITE_ATTRIBUTES, WRITE_EA.
    const UNSAFE_RIGHTS: u32 = 0x10000 | 0x40000 | 0x80000 | 0x40 | 0x100 | 0x10;
    for ace in sd.dacl {
        if ace.ty == ALLOW
            && ace.flags & INHERIT_ONLY == 0
            && !trusted(ace.sid)
            && file_rights(ace.mask) & UNSAFE_RIGHTS != 0
        {
            return Err("untrusted ancestor access");
        }
    }
    Ok(())
}

impl Kind {
    fn flags(self) -> u8 {
        if self == Self::Directory { OICI } else { 0 }
    }

    fn accepts(self, flags: u8) -> bool {
        flags == self.flags() || (self == Self::File && flags == INHERITED)
    }

    pub(crate) fn judge(self, bytes: &[u8], user: &[u8]) -> Check {
        let sd = parse(bytes)?;
        if sd.owner != user {
            return Err("wrong owner");
        }
        if self != Self::File && sd.control & DACL_PROTECTED == 0 {
            return Err("unprotected DACL");
        }
        let Some((deny, allows)) = sd.dacl.split_first() else {
            return Err("missing network deny");
        };
        if deny.ty != DENY || deny.sid != NETWORK {
            return Err("network deny must be first");
        }
        if !self.accepts(deny.flags) || file_rights(deny.mask) != FULL {
            return Err("incomplete network deny");
        }
        if self == Self::Pipe && allows.len() != 1 {
            return Err("unexpected pipe ACE count");
        }
        let mut granted = false;
        for ace in allows {
            if ace.ty != ALLOW || ace.flags & !0x1f != 0 {
                return Err("unexpected allow entry");
            }
            if ace.sid == user {
                if !self.accepts(ace.flags) {
                    return Err("unexpected allow entry");
                }
                if granted || file_rights(ace.mask) != FULL {
                    return Err("invalid owner grant");
                }
                granted = true;
            } else if self == Self::Pipe || (ace.sid != SYSTEM && ace.sid != ADMINS) {
                return Err("untrusted grant");
            }
        }
        if !granted {
            return Err("missing owner grant");
        }
        let [label] = sd.sacl.as_slice() else {
            return Err("expected one mandatory label");
        };
        if label.sid != MEDIUM || label.mask != NW_NR || !self.accepts(label.flags) {
            return Err("wrong mandatory label");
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
            mask: NW_NR,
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
