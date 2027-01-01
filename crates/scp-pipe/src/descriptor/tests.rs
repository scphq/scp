use super::*;

const KINDS: [Kind; 3] = [Kind::Directory, Kind::File, Kind::Pipe];
const USER: &[u8] = &[
    1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 5, 0, 0, 0, 6, 0, 0, 0, 7, 0, 0, 0, 233, 3, 0, 0,
];
const OTHER: &[u8] = &[
    1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 5, 0, 0, 0, 6, 0, 0, 0, 7, 0, 0, 0, 234, 3, 0, 0,
];
const EVERYONE: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
const USERS: &[u8] = &[1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 33, 2, 0, 0];
const AUTHENTICATED: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 11, 0, 0, 0];
const INTERACTIVE: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 4, 0, 0, 0];
const LOW: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 16, 0, 16, 0, 0];
const HIGH: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 16, 0, 48, 0, 0];

fn built(kind: Kind) -> Vec<u8> {
    kind.build(USER)
        .unwrap()
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
}

#[test]
fn created_descriptors() {
    for kind in KINDS {
        let bytes = built(kind);
        assert!(kind.build(&USER[..20]).is_err());
        assert_eq!(parse(&bytes).unwrap().control, 0xb014);
        for judge in KINDS {
            // An explicit protected file and a pipe have the same descriptor.
            let accepted = (kind == Kind::Directory) == (judge == Kind::Directory);
            assert_eq!(judge.judge(&bytes, USER).is_ok(), accepted, "{kind:?}");
        }
        for end in 0..bytes.len() {
            for judge in KINDS {
                assert!(judge.judge(&bytes[..end], USER).is_err(), "{end}");
            }
            assert!(ancestor(&bytes[..end], USER).is_err(), "{end}");
        }
    }
}

#[test]
fn owner_and_control() {
    for kind in KINDS {
        let bytes = built(kind);
        let sd = parse(&bytes).unwrap();
        for owner in [OTHER, ADMINS, SYSTEM, INSTALLER] {
            let wrong = encode(owner, &sd.dacl, &sd.sacl);
            assert_eq!(kind.judge(&wrong, USER), Err("wrong owner"));
        }
        for (index, mask, reason) in [
            (2, 4, "absent DACL"),
            (3, 128, "absolute descriptor"),
            (16, bytes[16], "null DACL"),
            (16, 1, "invalid descriptor offset"),
            (20, 1, "invalid descriptor SID"),
        ] {
            let mut bad = bytes.clone();
            bad[index] ^= mask;
            assert_eq!(kind.judge(&bad, USER), Err(reason));
        }
        let mut unprotected = bytes.clone();
        unprotected[3] &= !0x10;
        let expected = if kind == Kind::File {
            Ok(())
        } else {
            Err("unprotected DACL")
        };
        assert_eq!(kind.judge(&unprotected, USER), expected);
    }
}

#[test]
fn dacl_mutations() {
    for kind in KINDS {
        let bytes = built(kind);
        let sd = parse(&bytes).unwrap();
        let d = sd.dacl[0];
        let a = sd.dacl[1];
        let check = |entries: &[Ace<'_>]| kind.judge(&encode(USER, entries, &sd.sacl), USER);
        let weak = FULL & !1;
        for (deny, allow, reason) in [
            (a, d, "network deny must be first"),
            (Ace { mask: weak, ..d }, a, "incomplete network deny"),
            (Ace { sid: OTHER, ..d }, a, "network deny must be first"),
            (d, Ace { mask: weak, ..a }, "invalid owner grant"),
            (d, Ace { ty: 5, ..a }, "unexpected ACE type"),
            (d, Ace { ty: 9, ..a }, "unexpected ACE type"),
        ] {
            assert_eq!(check(&[deny, allow]), Err(reason));
        }
        assert_eq!(check(&[a]), Err("network deny must be first"));
        for flags in [d.flags | INHERIT_ONLY, d.flags ^ OICI] {
            assert_eq!(
                check(&[Ace { flags, ..d }, a]),
                Err("incomplete network deny")
            );
            assert_eq!(
                check(&[d, Ace { flags, ..a }]),
                Err("unexpected allow entry")
            );
        }
        for sid in [
            EVERYONE,
            USERS,
            AUTHENTICATED,
            INTERACTIVE,
            OTHER,
            INSTALLER,
        ] {
            let bad = Ace { sid, ..a };
            assert_eq!(check(&[d, bad]), Err("untrusted grant"));
            let reason = if kind == Kind::Pipe {
                "unexpected pipe ACE count"
            } else {
                "untrusted grant"
            };
            assert_eq!(check(&[d, a, bad]), Err(reason));
        }
        for sid in [SYSTEM, ADMINS] {
            let expected = if kind == Kind::Pipe {
                Err("unexpected pipe ACE count")
            } else {
                Ok(())
            };
            assert_eq!(check(&[d, a, Ace { sid, ..a }]), expected);
            assert_eq!(check(&[d, a, grant(sid, 0, FULL)]), expected);
        }
        let generic = 0x1000_0000;
        assert_eq!(
            check(&[Ace { mask: generic, ..d }, Ace { mask: generic, ..a }]),
            Ok(())
        );
    }
}

#[test]
fn labels() {
    for kind in KINDS {
        let bytes = built(kind);
        let sd = parse(&bytes).unwrap();
        let label = sd.sacl[0];
        let check = |labels: &[Ace<'_>]| kind.judge(&encode(USER, &sd.dacl, labels), USER);
        assert_eq!(check(&[]), Err("expected one mandatory label"));
        assert_eq!(check(&[label; 2]), Err("expected one mandatory label"));
        for sid in [LOW, HIGH, OTHER] {
            assert_eq!(check(&[Ace { sid, ..label }]), Err("wrong mandatory label"));
        }
        let mut absent = bytes[..usize::from(bytes[12])].to_vec();
        absent[2] &= !0x10;
        absent[12..16].fill(0);
        assert_eq!(
            kind.judge(&absent, USER),
            Err("expected one mandatory label")
        );
        for mask in [1, 2, 7] {
            assert_eq!(
                check(&[Ace { mask, ..label }]),
                Err("wrong mandatory label")
            );
        }
        for flags in [0, 1, 2, OICI, INHERIT_ONLY, INHERITED, INHERITED | OICI] {
            let valid = match kind {
                Kind::Directory => flags == OICI,
                Kind::File => flags == 0 || flags == INHERITED,
                Kind::Pipe => flags == 0,
            };
            let expected = if valid {
                Ok(())
            } else {
                Err("wrong mandatory label")
            };
            assert_eq!(check(&[Ace { flags, ..label }]), expected);
        }
    }
}

#[test]
fn inherited_file() {
    let bytes = built(Kind::File);
    let mut sd = parse(&bytes).unwrap();
    for ace in sd.dacl.iter_mut().chain(&mut sd.sacl) {
        ace.flags = INHERITED;
    }
    let mut file = encode(USER, &sd.dacl, &sd.sacl);
    file[3] &= !0x30;
    assert_eq!(Kind::File.judge(&file, USER), Ok(()));
    assert_eq!(Kind::Pipe.judge(&file, USER), Err("unprotected DACL"));
}

#[test]
fn malformed_acl() {
    for kind in KINDS {
        let bytes = built(kind);
        let start = usize::from(bytes[16]);
        for (index, value, reason) in [
            (0, 5, "invalid ACL"),
            (2, 4, "invalid ACL"),
            (4, 1, "trailing ACL bytes"),
            (4, 3, "short ACE"),
            (10, 4, "invalid ACE size"),
            (10, 24, "invalid ACE SID"),
            (17, 16, "invalid ACE SID"),
        ] {
            let mut bad = bytes.clone();
            bad[start + index] = value;
            assert_eq!(kind.judge(&bad, USER), Err(reason));
        }
        let mut overlap = bytes.clone();
        overlap[12] = bytes[16];
        assert_eq!(
            kind.judge(&overlap, USER),
            Err("overlapping descriptor fields")
        );
        let mut bad = bytes;
        bad.extend([0; 4]);
        assert_eq!(kind.judge(&bad, USER), Err("invalid ACL"));
    }
}

fn grant(sid: &[u8], flags: u8, mask: u32) -> Ace<'_> {
    Ace {
        ty: ALLOW,
        flags,
        mask,
        sid,
    }
}

#[test]
fn default_ancestors() {
    let rx = 0x1200a9;
    let root = [
        grant(ADMINS, OICI, FULL),
        grant(SYSTEM, OICI, FULL),
        grant(USERS, OICI, rx),
        grant(AUTHENTICATED, 0, 4),
        grant(AUTHENTICATED, OICI | INHERIT_ONLY, 0x1301bf),
    ];
    let root_label = Ace {
        ty: LABEL,
        flags: 1 | 4 | INHERIT_ONLY,
        mask: 1,
        sid: HIGH,
    };
    let users = [
        grant(SYSTEM, OICI, FULL),
        grant(ADMINS, OICI, FULL),
        grant(USERS, OICI, rx),
        grant(EVERYONE, OICI, rx),
    ];
    let profile = [
        grant(SYSTEM, OICI, FULL),
        grant(ADMINS, OICI, FULL),
        grant(USER, OICI, FULL),
    ];
    let local = [
        grant(SYSTEM, INHERITED | OICI, FULL),
        grant(ADMINS, INHERITED | OICI, FULL),
        grant(USER, INHERITED | OICI, FULL),
    ];
    for bytes in [
        encode(INSTALLER, &root, &[root_label]),
        encode(SYSTEM, &users, &[]),
        encode(USER, &profile, &[]),
        encode(USER, &local, &[]),
        encode(ADMINS, &[grant(INSTALLER, OICI, FULL)], &[]),
    ] {
        assert_eq!(ancestor(&bytes, USER), Ok(()));
    }
}

#[test]
fn ancestor_rights() {
    let wrong = encode(OTHER, &[], &[]);
    assert_eq!(ancestor(&wrong, USER), Err("untrusted ancestor owner"));
    for mask in [
        0x10000,
        0x40,
        0x40000,
        0x80000,
        0x100,
        0x10,
        0x4000_0000,
        0x1000_0000,
    ] {
        let check = |flags| ancestor(&encode(USER, &[grant(OTHER, flags, mask)], &[]), USER);
        assert_eq!(check(0), Err("untrusted ancestor access"));
        assert_eq!(check(INHERITED), Err("untrusted ancestor access"));
        assert_eq!(check(INHERIT_ONLY | OICI), Ok(()));
    }
    for mask in [2, 4, 0x8000_0000, 0x2000_0000] {
        let bytes = encode(USER, &[grant(OTHER, OICI, mask)], &[]);
        assert_eq!(ancestor(&bytes, USER), Ok(()));
    }
}
