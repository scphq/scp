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
const ACCESS: &str = "read duplex instance folder lock publication raw";
const DESCRIPTORS: &str =
    "unprotected missing order partial everyone null absent nw nwnr low good raw";
const FILES: &str = "absent flags nw nwnr unprotected everyone good \
                     file-unlabelled file-absent file-nwnr file-everyone file-good";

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
                ("s", "a", "admin-peer system-peer client-peer"),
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
                ("s", "a", "nobody read-peer duplex-peer raw"),
                (
                    "b",
                    "b",
                    "read duplex instance folder lock publication inherited-file \
                     public-file public-pipe",
                ),
                ("c", "a", ACCESS),
            ],
            "serving denied controls read-open duplex-open complete raw tried-raw",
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
            10,
            &[
                (
                    "s",
                    "a",
                    "nobody low-peer medium-peer read-peer duplex-peer raw",
                ),
                (
                    "c",
                    "a",
                    "spawn existing read duplex instance folder lock publication raw",
                ),
            ],
            "serving low-open denied controls read-open duplex-open complete raw tried-raw",
        ),
        case(
            11,
            &[
                ("s", "service", "anonymous default"),
                ("c", "a", "anonymous default"),
            ],
            "anonymous sent-anonymous seen-anonymous default sent-default seen-default",
        ),
        case(
            12,
            &[
                (
                    "s",
                    "a",
                    "first reject loopback grant authz-local authz-network authz-grant \
                     local only-local raw last",
                ),
                (
                    "c",
                    "a",
                    "first local-reject reject local-loopback loopback local-grant grant \
                     local-product product raw last",
                ),
            ],
            "first sent-first seen-first last sent-last seen-last raw tried-raw",
        ),
        case(
            13,
            &[
                (
                    "s",
                    "a",
                    "public free-public bind-public private free-private bind-private",
                ),
                ("b", "b", "public private"),
            ],
            "name public release-public closed-public finished-public \
             private release-private closed-private finished-private",
        ),
        case(
            14,
            &[
                ("s", "a", "published"),
                ("b", "b", "matching other raw"),
                ("c", "a", "owner raw"),
            ],
            "serving other tried-other raw tried-raw",
        ),
        case(
            15,
            &[
                ("s", "a", "equal unequal"),
                ("other", "a", "second raw"),
                ("c", "a", "pid raw good"),
            ],
            "published second tried-second raw tried-raw gone serving available connected",
        ),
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
                (
                    "c",
                    "a",
                    "start0 start1 start2 old1 old2 current0 current1 current2",
                ),
            ],
            "start0 start1 start2 accepted0 accepted1 accepted2 finish0 finish1 finish2",
        ),
        case(18, &[("s", "a", "")], "separate-w0 separate-w1 both"),
        case(19, &[("s", "a", "")], ""),
        case(
            20,
            &[(
                "s",
                "a",
                "free-empty ours-empty empty free-half ours-half half free-upper ours-upper upper \
                 free-crlf ours-crlf crlf free-long ours-long long free-dead ours-dead dead \
                 missing another reused admin system good hard dial-hard free-hard acquire-hard \
                 intact-hard symbolic dial-symbolic free-symbolic acquire-symbolic \
                 intact-symbolic folder-link folder folder-intact",
            )],
            "",
        ),
        case(
            21,
            &[
                ("s", "a", "after open recheck control"),
                ("b", "b", "resume-after resume-open raw"),
                ("c", "a", "after open recheck control raw"),
            ],
            "dead-after resume-after tried-resume-after counted-after at-open dead-open \
             resume-open tried-resume-open counted-open at-recheck resume-recheck \
             tried-recheck at-first resume-first at-last resume-last tried-control raw tried-raw",
        ),
        case(23, &[("a", "a", "label local-low explicit normal")], ""),
        case(24, &[("a", "a", "file folder none")], ""),
        case(
            25,
            &[
                ("s", "a", "serving"),
                ("c", "a", "spawn folder lock publication pipe"),
            ],
            "serving complete",
        ),
        case(
            27,
            &[("s", "a", "taken"), ("c", "a", "spawn first occupied")],
            "serving first taken complete",
        ),
        case(
            28,
            &[
                (
                    "s",
                    "a",
                    "crash start echo close withdrawn lock ours-lock publication ours-publication",
                ),
                ("c", "a", "spawn answer lock publication"),
            ],
            "stale serving answered ready-for-lock held-lock release-lock free-lock \
             ready-for-publication held-publication release-publication free-publication",
        ),
        case(
            29,
            &[
                ("s", "a", "filter unchanged retry steps"),
                ("h", "a", "batch filter"),
                ("c", "a", "before batch after"),
            ],
            "serving accepted request-batch pending-batch break-batch release-batch closed-batch \
             answered request-filter pending-filter break-filter release-filter closed-filter",
        ),
        Case {
            seconds: 150,
            ..case(
                30,
                &[
                    ("s", "a", "restarts"),
                    (
                        "c",
                        "a",
                        "f0 f2 f4 f6 f8 delayed thread0 thread1 thread2 thread3 \
                         outcomes crossings retries",
                    ),
                ],
                "delayed publish return-f9 dialing finished",
            )
        },
        case(
            31,
            &[(
                "s",
                "a",
                "kept-idle kept-rename kept-lock kept-pending kept-dial kept-accept kept-moved \
                 record-idle record-size record-stop record-reason record-client record-server \
                 record-withdrawn record-free record-dial \
                 free-idle free-stop free-reason free-client free-server free-free free-dial \
                 lock-idle lock-held lock-free lock-stop lock-reason lock-client lock-server \
                 lock-survived lock-dial \
                 folder-idle folder-narrow folder-stop folder-reason folder-client folder-server \
                 folder-retained folder-restore folder-free folder-dial \
                 publication-idle publication-busy publication-pending publication-stop \
                 publication-reason publication-client publication-server publication-free \
                 publication-dial",
            )],
            "",
        ),
        case(
            32,
            &[(
                "s",
                "a",
                "spawn lock-held client close pipe-gone lock-free folder-free control-held \
                 control-live joined control-free control-gone",
            )],
            "live checked",
        ),
        case(
            33,
            &[
                (
                    "s",
                    "a",
                    "crash-exit crash-start crash-echo close-ok close-gone close-start close-echo \
                     foreign-close foreign-busy foreign-free",
                ),
                (
                    "c",
                    "a",
                    "crash-held crash-size crash-unlinked crash-old crash-new crash-gone crash-dial \
                     crash-peer crash-line close-held close-size close-absent close-unlinked \
                     close-old close-new close-gone close-dial close-peer close-line \
                     foreign-held foreign-absent",
                ),
            ],
            "crash held-crash serving-crash answered-crash close held-close closed-close \
             absent-close serving-close answered-close foreign held-foreign closed-foreign \
             released-foreign",
        ),
    ]
}

fn numbered(count: usize, keys: &[&str]) -> String {
    (0..count)
        .flat_map(|n| keys.iter().map(move |key| format!("{key}{n}")))
        .collect::<Vec<_>>()
        .join(" ")
}

impl Case {
    pub fn children(&self) -> Vec<(String, &'static str, String)> {
        let child = |role: &str, names: &str| (role.to_owned(), "a", names.to_owned());
        let low = |names: &str| ("low".to_owned(), "low", names.to_owned());
        match self.id {
            10 => vec![low(
                "existing read duplex instance folder lock publication low-pipe",
            )],
            18 => (0..8)
                .map(|i| {
                    let mut names = numbered(20, &["round"]);
                    if i < 2 {
                        names.push_str(" separate");
                    }
                    child(&format!("w{i}"), &names)
                })
                .collect(),
            19 => (0..8)
                .map(|i| child(&format!("crash{i}"), "step"))
                .collect(),
            20 => vec![child("dead", "pid")],
            21 => ["after", "open", "recheck", "control"]
                .into_iter()
                .map(|key| child(key, "published"))
                .collect(),
            25 => vec![low("folder lock publication pipe")],
            27 => vec![low("pipe")],
            28 => vec![low("lock publication"), child("seed", "stale")],
            30 => (0..10)
                .map(|n| format!("f{n}"))
                .chain((0..=100).map(|n| format!("r{n}")))
                .map(|name| child(&name, "ours published close"))
                .collect(),
            32 => vec![child("heir", "alive")],
            33 => vec![child("seed", "stale")],
            _ => Vec::new(),
        }
    }

    pub fn reports(&self) -> Vec<(String, &'static str, String)> {
        let top = self.roles.iter().map(|&(role, account, names)| {
            let names = match self.id {
                18 => numbered(20, &["round", "next"]),
                19 => numbered(8, &["exit", "files", "absent", "fresh", "echo"]),
                _ => names.to_owned(),
            };
            (role.to_owned(), account, names)
        });
        top.chain(self.children()).collect()
    }

    pub fn events(&self) -> Vec<String> {
        let mut names = vec!["start".to_owned(), "stop".to_owned()];
        for (role, account, _) in self.roles {
            if *account != "admin" {
                names.push(format!("ready-{role}"));
                names.push(format!("done-{role}"));
            }
        }
        for (role, _, _) in self.children() {
            names.push(format!("ready-{role}"));
            if role == "low" {
                names.push("done-low".into());
            }
            if self.id == 21 {
                names.push(format!("live-{role}"));
                names.push(format!("end-{role}"));
            }
            if self.id == 30 {
                for key in ["live", "stop", "closed"] {
                    names.push(format!("{key}-{role}"));
                }
            }
        }
        match self.id {
            12 => {
                for key in ["reject", "loopback", "grant", "product"] {
                    names.push(key.to_owned());
                    for prefix in ["local", "free", "tried", "seen"] {
                        names.push(format!("{prefix}-{key}"));
                    }
                }
            }
            18 => {
                for n in 0..20 {
                    names.push(format!("go-{n}"));
                    names.push(format!("release-{n}"));
                    for w in 0..8 {
                        for key in ["waiting", "reported", "closed"] {
                            names.push(format!("{key}-{n}-w{w}"));
                        }
                    }
                }
            }
            30 => {
                for n in [0, 2, 4, 6, 8] {
                    for key in ["at", "resume", "return"] {
                        names.push(format!("{key}-f{n}"));
                    }
                }
            }
            _ => {}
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
    let mut checks = 0;
    for case in cases() {
        assert!(ids.insert(case.id));
        assert!((1..=150).contains(&case.seconds));
        let events = case.events();
        assert_eq!(events.iter().collect::<BTreeSet<_>>().len(), events.len());
        let mut roles = BTreeSet::new();
        for (role, _, names) in case.reports() {
            assert!(roles.insert(role));
            let mut file = String::new();
            for name in names.split_whitespace() {
                file.push_str(&format!("check={name}\tok\texpected\tgot\n"));
            }
            let count = names.split_whitespace().count();
            checks += count;
            file.push_str(&format!("end={count}\n"));
            assert_eq!(crate::report::judge(Some(&file), &names), Ok(count));
        }
        assert!(!roles.is_empty());
    }
    assert_eq!(checks, 1003);
    assert_eq!(ids.len(), 32);
    assert_eq!(ids, (1..=33).filter(|id| *id != 26).collect());
}
