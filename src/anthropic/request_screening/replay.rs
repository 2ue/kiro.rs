//! Local-only replay. No request or upstream response body is written to logs.
use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

#[test]
#[ignore = "needs local private corpus and rule exports"]
fn replay_lanjie() {
    let dir = PathBuf::from(std::env::var_os("KIRO_ALIGNMENT_DIR").unwrap());
    let file = |name: &str| File::open(dir.join(name)).unwrap();
    let load = |name: &str| {
        let config = RequestScreeningConfig {
            rules: serde_json::from_reader(file(name)).unwrap(),
            ..Default::default()
        };
        config.validate().unwrap();
        config
    };
    let reference = load("reference.json");
    let candidate = load("candidate.json");
    let native = load("k.json");
    let mut output = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("replay.jsonl"))
        .unwrap();
    #[derive(Deserialize)]
    struct Case<'a> {
        #[serde(borrow)]
        body: &'a RawValue,
    }
    for (i, row) in BufReader::new(file("cases.jsonl")).lines().enumerate() {
        let row = row.unwrap();
        let sample = serde_json::from_str::<Case>(&row).unwrap();
        let evaluate = |config: &RequestScreeningConfig| match inspect(
            sample.body.get().as_bytes(),
            config,
            "/v1/messages",
            None,
            true,
        ) {
            Ok(hits) => serde_json::json!(
                hits.into_iter()
                    .map(|h| (h.rule, h.action))
                    .collect::<std::collections::BTreeMap<_, _>>()
            ),
            Err(_) => serde_json::Value::Null,
        };
        let result = serde_json::json!({"row":i,"reference":evaluate(&reference),"candidate":evaluate(&candidate),"native":evaluate(&native)});
        writeln!(output, "{result}").unwrap();
    }
}
