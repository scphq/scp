pub struct Case {
    pub id: u8,
    pub roles: &'static [(&'static str, &'static str, &'static str)],
    pub events: &'static str,
    pub seconds: u64,
}

const fn case(
    id: u8,
    roles: &'static [(&'static str, &'static str, &'static str)],
    events: &'static str,
) -> Case {
    Case {
        id,
        roles,
        events,
        seconds: 45,
    }
}

const TOKEN: &str = "interactive local logon";
const ACCESS: &str = "read duplex instance folder lock publication";
const DESCRIPTORS: &str =
    "unprotected missing order partial everyone null absent nw nwnr low good raw";
const FILES: &str = "absent flags nw nwnr unprotected everyone good \
                     file-absent file-nwnr file-everyone file-good";

pub fn cases() -> Vec<Case> {
    vec![
        case(1, &[("a", "a", TOKEN), ("b", "b", TOKEN)], ""),
        case(
            22,
            &[("s", "a", "unset default walk answer"), ("c", "a", "echo")],
            "serving",
        ),
        case(
            2,
            &[
                (
                    "s",
                    "a",
                    "directory acquire bind publish peer line bulk timeout resumed",
                ),
                ("c", "a", "existing dial peer line bulk closed resumed"),
            ],
            "serving",
        ),
        case(
            3,
            &[
                ("s", "a", "admin-peer client-peer"),
                ("c", "a", "ordinary"),
                ("admin", "admin", "token broker client absent elevated"),
            ],
            "serving tested accepted",
        ),
        case(
            4,
            &[("s", "a", "published"), ("c", "a", "pipe unprotected")],
            "serving read",
        ),
        case(
            5,
            &[(
                "s",
                "a",
                "folder lock publication inherited verified normal",
            )],
            "",
        ),
        case(
            6,
            &[
                ("s", "a", "nobody read-peer duplex-peer"),
                (
                    "b",
                    "b",
                    "read duplex instance folder lock publication public-file public-pipe",
                ),
                ("c", "a", ACCESS),
            ],
            "serving denied controls read-open duplex-open complete",
        ),
        case(
            7,
            &[("s", "a", DESCRIPTORS), ("c", "a", DESCRIPTORS)],
            DESCRIPTORS,
        ),
        case(
            8,
            &[
                (
                    "s",
                    "a",
                    "control accept reason withdrawn free later-accept later-publish",
                ),
                ("c", "a", "control changed"),
            ],
            "baseline opened serving changed checked",
        ),
        case(9, &[("s", "a", FILES)], ""),
        case(
            16,
            &[
                (
                    "s",
                    "a",
                    "first waiting reason withdrawn free later-accept later-publish fresh second",
                ),
                ("c", "a", "first absent raw second"),
                ("b", "b", "empty raw"),
            ],
            "serving closed released substitute tried raw-open raw-done restart again",
        ),
        case(
            17,
            &[
                ("s", "a", "case slash trailing other runs names"),
                ("c", "a", "start0 start1 start2 old1 old2"),
            ],
            "start0 start1 start2 finish0 finish1 finish2",
        ),
        case(23, &[("a", "a", "label local-low explicit normal")], ""),
        case(24, &[("a", "a", "file folder none")], ""),
    ]
}

impl Case {
    pub fn events(&self) -> Vec<String> {
        let mut names = vec!["start".to_owned(), "stop".to_owned()];
        for (role, account, _) in self.roles {
            if *account != "admin" {
                names.push(format!("ready-{role}"));
                names.push(format!("done-{role}"));
            }
        }
        names.extend(self.events.split_whitespace().map(str::to_owned));
        if self.id == 7 {
            for row in self.events.split_whitespace() {
                names.push(format!("finish-{row}"));
            }
        }
        names
    }
}

pub fn self_test() {
    use std::collections::BTreeSet;

    let mut ids = BTreeSet::new();
    for case in cases() {
        assert!(ids.insert(case.id));
        assert!((1..=150).contains(&case.seconds));
        let events = case.events();
        assert_eq!(events.iter().collect::<BTreeSet<_>>().len(), events.len());
        let mut roles = BTreeSet::new();
        for &(role, _, names) in case.roles {
            assert!(roles.insert(role));
            let mut file = String::new();
            for name in names.split_whitespace() {
                file.push_str(&format!("check={name}\tok\texpected\tgot\n"));
            }
            let count = names.split_whitespace().count();
            file.push_str(&format!("end={count}\n"));
            assert_eq!(crate::report::judge(Some(&file), names), Ok(count));
        }
        assert!(!roles.is_empty());
    }
    assert!(!ids.is_empty());
}
