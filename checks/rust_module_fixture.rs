//! Compiled only on the QA host. The release package contains no test modules.
use std::io::{self, Read};

fn main() {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw).unwrap();
    assert!(std::env::vars().next().is_none());
    if raw.contains("\"phase\":\"payment\"") {
        let field = |key: &str| {
            raw.split(&format!("\"{key}\":\""))
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
        };
        if raw.contains("\"name\":\"webhook\"") {
            println!(r#"{{"result":{{"order_id":"{}"}}}}"#, field("body"));
        } else {
            let order = field("order_id");
            assert_eq!(field("amount"), "125.00");
            assert_eq!(field("currency"), "RUB");
            if raw.contains("\"name\":\"create\"") {
                println!(
                    r#"{{"result":{{"order_id":"{order}","provider_payment_id":"p{order}","payment_url":"https://example.invalid/{order}"}}}}"#
                );
            } else {
                assert_eq!(field("provider_payment_id"), format!("p{order}"));
                println!(
                    r#"{{"result":{{"order_id":"{order}","provider_payment_id":"p{order}","status":"succeeded","amount":"125.00","currency":"RUB"}}}}"#
                );
            }
        }
    } else if raw.contains("\"phase\":\"operation\"") {
        assert!(raw.contains("\"state\":null"), "operation was replayed");
        println!(
            r#"{{"result":42,"state":42,"schedule":[{{"name":"task","run_at":{},"payload":{{}}}}],"bind":{{"name":"delivery","reference":"test"}}}}"#,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        );
    } else if raw.contains("\"phase\":\"query\"") {
        println!("{{\"result\":{}}}", raw.contains("\"state\":42"));
    } else if raw.contains("\"phase\":\"command\"") {
        println!(
            r#"{{"result":{{"text":"hello","buttons":[{{"label":"more","callback":"more","data":"yes"}}]}}}}"#
        );
    } else if raw.contains("\"phase\":\"callback\"") {
        println!(r#"{{"result":{{"text":"ok"}}}}"#);
    } else {
        println!(r#"{{"result":true}}"#);
    }
}
