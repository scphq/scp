use scp_pipe::{Holder, RunId, directory_bytes, encode_publication, parse_publication, pipe_name};
use serde_json::Value;

fn hex(value: &Value) -> Vec<u8> {
    let text = value.as_str().unwrap();
    let (pairs, remainder) = text.as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty(), "odd number of hex digits");
    assert!(text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    pairs
        .iter()
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .map(|pair| u8::from_str_radix(pair, 16).unwrap())
        .collect()
}

fn run(case: &Value) -> RunId {
    let text = case["run"].as_str().unwrap();
    let run = RunId::parse(text).unwrap();
    let bytes = hex(&case["run"]).try_into().unwrap();
    assert_eq!(run, RunId::from_bytes(bytes));
    assert_eq!(run.to_string(), text);
    run
}

fn cases<'a>(fixture: &'a Value, section: &str) -> &'a [Value] {
    let cases = fixture[section].as_array().unwrap();
    assert!(!cases.is_empty(), "empty section {section}");
    cases
}

#[test]
fn pipe_vectors() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/pipe-names.json")).unwrap();
    assert_eq!(fixture.as_object().unwrap().len(), 4);
    for case in cases(&fixture, "names") {
        let name = pipe_name(&hex(&case["sid"]), &hex(&case["dir"]), &run(case));
        assert_eq!(name, case["name"].as_str().unwrap(), "{case}");
        assert!(name.is_ascii() && name.len() == 175);
    }
    for case in cases(&fixture, "directories") {
        let path: Vec<u16> = serde_json::from_value(case["path"].clone()).unwrap();
        let actual = directory_bytes(&path);
        if case["reject"] == true {
            assert!(actual.is_err(), "{case}");
        } else {
            assert_eq!(actual.unwrap(), hex(&case["bytes"]), "{case}");
        }
    }
    for case in cases(&fixture, "holders") {
        let bytes = hex(&case["bytes"]);
        let actual = Holder::parse(&bytes);
        if case["reject"] == true {
            assert!(actual.is_err(), "{case}");
        } else {
            let holder = Holder {
                pid: case["pid"].as_u64().unwrap().try_into().unwrap(),
                created: case["created"].as_str().unwrap().parse().unwrap(),
                run: run(case),
            };
            assert_eq!(actual.unwrap(), holder, "{case}");
            assert_eq!(holder.encode().as_bytes(), bytes, "{case}");
        }
    }
    for case in cases(&fixture, "publications") {
        let bytes = hex(&case["bytes"]);
        let actual = parse_publication(&bytes);
        if case["reject"] == true {
            assert!(actual.is_err(), "{case}");
        } else {
            let expected = run(case);
            assert_eq!(actual.unwrap(), expected, "{case}");
            assert_eq!(encode_publication(&expected).as_bytes(), bytes, "{case}");
        }
    }
}
