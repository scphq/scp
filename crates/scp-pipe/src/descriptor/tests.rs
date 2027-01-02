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
        assert_eq!(parse(&bytes).unwrap().control, 0x9014);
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
fn label_list_is_not_marked_protected() {
    for kind in KINDS {
        let control = parse(&built(kind)).unwrap().control;
        assert_eq!(control & 0x2000, 0, "{kind:?}");
    }
}

#[test]
fn owner_and_control() {
    for kind in KINDS {
        let bytes = built(kind);
        let sd = parse(&bytes).unwrap();
        for owner in [OTHER, ADMINS, SYSTEM, INSTALLER] {
            let wrong = encode(owner, &sd.dacl, &sd.sacl);
            assert_eq!(kind.judge(&wrong, USER), Err("wrong owner".into()));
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
            assert_eq!(kind.judge(&bad, USER), Err(reason.into()));
        }
        let mut unprotected = bytes.clone();
        unprotected[3] &= !0x10;
        let expected = if kind == Kind::File {
            Ok(())
        } else {
            Err("unprotected DACL".into())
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
            assert_eq!(check(&[deny, allow]), Err(reason.into()));
        }
        assert_eq!(check(&[a]), Err("network deny must be first".into()));
        for flags in [d.flags | INHERIT_ONLY, d.flags ^ OICI] {
            assert_eq!(
                check(&[Ace { flags, ..d }, a]),
                Err("incomplete network deny".into())
            );
            assert_eq!(
                check(&[d, Ace { flags, ..a }]),
                Err("unexpected allow entry".into())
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
            assert_eq!(check(&[d, bad]), Err("untrusted grant".into()));
            let reason = if kind == Kind::Pipe {
                "unexpected pipe ACE count"
            } else {
                "untrusted grant"
            };
            assert_eq!(check(&[d, a, bad]), Err(reason.into()));
        }
        for sid in [SYSTEM, ADMINS] {
            let expected = if kind == Kind::Pipe {
                Err("unexpected pipe ACE count".into())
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
        assert_eq!(label.mask, 7);
        for entries in [&[][..], &[label; 2][..]] {
            assert!(matches!(check(entries), Err(Refusal::Label(_))));
        }
        for sid in [LOW, HIGH, OTHER] {
            let error = check(&[Ace { sid, ..label }]).unwrap_err();
            assert!(matches!(error, Refusal::Label(text) if text.contains(&sid_text(sid))));
        }
        let mut absent = bytes[..usize::from(bytes[12])].to_vec();
        absent[2] &= !0x10;
        absent[12..16].fill(0);
        assert!(matches!(kind.judge(&absent, USER), Err(Refusal::Label(_))));
        assert_eq!(ancestor(&absent, USER), Ok(()));
        let extra = (3..32).flat_map(|bit| (0..=7).map(move |m| m | (1 << bit)));
        for mask in (0..=7).chain(extra).chain([u32::MAX]) {
            let result = check(&[Ace { mask, ..label }]);
            if mask == 7 {
                assert_eq!(result, Ok(()));
            } else {
                let expected = format!("S-1-16-8192 mask {mask:#x} ");
                assert!(matches!(result, Err(Refusal::Label(text)) if text.contains(&expected)));
            }
        }
        for flags in [0, 1, 2, OICI, INHERIT_ONLY, INHERITED, INHERITED | OICI] {
            let valid = match kind {
                Kind::Directory => flags == OICI,
                Kind::File => flags == 0 || flags == INHERITED,
                Kind::Pipe => flags == 0,
            };
            assert_eq!(check(&[Ace { flags, ..label }]).is_ok(), valid);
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
    assert_eq!(
        Kind::Pipe.judge(&file, USER),
        Err("unprotected DACL".into())
    );
}

#[test]
fn malformed_acl() {
    for kind in KINDS {
        let bytes = built(kind);
        let start = usize::from(bytes[16]);
        for (index, value, reason) in [
            (0, 5, "invalid ACL"),
            (2, 4, "invalid ACL"),
            (4, 3, "short ACE"),
            (10, 4, "invalid ACE size"),
            (10, 16, "invalid ACE SID"),
            (10, 19, "invalid ACE size"),
            (10, 252, "invalid ACE size"),
            (10, 24, "invalid ACE SID"),
            (17, 16, "invalid ACE SID"),
        ] {
            let mut bad = bytes.clone();
            bad[start + index] = value;
            assert_eq!(kind.judge(&bad, USER), Err(reason.into()));
        }
        let mut overlap = bytes.clone();
        overlap[12] = bytes[16];
        assert_eq!(
            kind.judge(&overlap, USER),
            Err("overlapping descriptor fields".into())
        );
        let mut bad = bytes;
        bad.extend([0; 4]);
        assert_eq!(kind.judge(&bad, USER), Err("invalid ACL".into()));
    }
}

#[test]
fn acl_capacity() {
    for kind in KINDS {
        for offset in [12, 16] {
            let mut bytes = built(kind);
            let start = usize::from(bytes[offset]);
            let size = usize::from(bytes[start + 2]);
            let end = start + size;
            bytes.splice(end..end, [0xff; 12]);
            bytes[start + 2] += 12;
            if offset == 16 {
                bytes[12] += 12;
            }
            assert_eq!(kind.judge(&bytes, USER), Ok(()));
            assert_eq!(ancestor(&bytes, USER), Ok(()));
            for (index, value) in [(2, 252), (4, 3), (10, 19), (10, 16), (10, 252)] {
                let mut bad = bytes.clone();
                bad[start + index] = value;
                assert!(kind.judge(&bad, USER).is_err());
                assert!(ancestor(&bad, USER).is_err());
            }
        }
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
    let creator_owner = &[1, 1, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0];
    let program_data = [
        grant(SYSTEM, OICI, FULL),
        grant(ADMINS, OICI, FULL),
        grant(creator_owner, OICI | INHERIT_ONLY, FULL),
        grant(USERS, OICI, rx),
        grant(USERS, 2, 0x116),
    ];
    assert_eq!(
        ancestor(&encode(SYSTEM, &program_data, &[]), USER),
        Err("S-1-5-32-545 has FILE_ADD_FILE".into())
    );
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
fn ancestor_labels() {
    let label = Ace {
        ty: LABEL,
        flags: 0,
        mask: 1,
        sid: MEDIUM,
    };
    let check = |labels: &[Ace<'_>]| ancestor(&encode(USER, &[], labels), USER);
    assert_eq!(check(&[]), Ok(()));
    assert!(check(&[label; 2]).is_err());
    for (sid, flags, mask, valid) in [
        (LOW, 0, 1, false),
        (LOW, INHERITED, 7, false),
        (LOW, OICI | INHERIT_ONLY, 1, true),
        (LOW, OICI | INHERIT_ONLY, 0, true),
        (MEDIUM, 0, 0, false),
        (MEDIUM, 0, 1, true),
        (MEDIUM, 0, 2, false),
        (MEDIUM, 0, 3, true),
        (MEDIUM, 0, 4, false),
        (MEDIUM, 0, 5, true),
        (MEDIUM, 0, 6, false),
        (MEDIUM, 0, 7, true),
        (HIGH, INHERITED, 6, false),
        (HIGH, OICI, 7, true),
        (USER, 0, 1, false),
        (OTHER, INHERIT_ONLY, 1, false),
        (MEDIUM, 0x80, 1, false),
        (HIGH, 0, 8, false),
    ] {
        let ace = Ace {
            sid,
            flags,
            mask,
            ..label
        };
        assert_eq!(check(&[ace]).is_ok(), valid);
    }
}

#[test]
fn ancestor_rights() {
    let wrong = encode(OTHER, &[], &[]);
    assert_eq!(
        ancestor(&wrong, USER),
        Err("untrusted ancestor owner".into())
    );
    for (mask, right) in [
        (2, "FILE_ADD_FILE"),
        (0x10000, "DELETE"),
        (0x40, "FILE_DELETE_CHILD"),
        (0x40000, "WRITE_DAC"),
        (0x80000, "WRITE_OWNER"),
        (0x100, "FILE_WRITE_ATTRIBUTES"),
        (0x10, "FILE_WRITE_EA"),
        (0x4000_0000, "FILE_ADD_FILE"),
        (0x1000_0000, "FILE_ADD_FILE"),
    ] {
        let check = |flags| ancestor(&encode(USER, &[grant(OTHER, flags, mask)], &[]), USER);
        for flags in [0, INHERITED] {
            assert_eq!(
                check(flags),
                Err(format!("S-1-5-21-5-6-7-1002 has {right}"))
            );
        }
        assert_eq!(check(INHERIT_ONLY | OICI), Ok(()));
    }
    for mask in [4, 0x8000_0000, 0x2000_0000] {
        let bytes = encode(USER, &[grant(OTHER, OICI, mask)], &[]);
        assert_eq!(ancestor(&bytes, USER), Ok(()));
    }
}
