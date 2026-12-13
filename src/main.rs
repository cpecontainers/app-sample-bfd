//! The smallest app worth installing on a gateway: a heartbeat.
//!
//! Every interval it prints one line of JSON and, when a collector is
//! configured, posts the same line to it. It does nothing useful. It is
//! here so the build, the size budget, the release and an install on
//! gateway firmware can all be proved before the first line of a real
//! app is written. Replace it.

mod report;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Settings come from the environment because that is the one channel
/// every software module runtime gives an app at install.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn heartbeat(time: u64, count: u64) -> String {
    format!(
        r#"{{"app":"app","version":"{}","time":{time},"count":{count}}}"#,
        env!("CARGO_PKG_VERSION")
    )
}

fn main() {
    let once = std::env::args().any(|a| a == "--once");
    let interval = env("APP_INTERVAL_SECONDS")
        .and_then(|v| v.parse().ok())
        .filter(|s| *s > 0)
        .unwrap_or(60);
    let collector = match env("APP_COLLECTOR_URL").map(|u| report::Url::parse(&u)) {
        Some(Ok(url)) => Some(url),
        Some(Err(e)) => {
            eprintln!("app: APP_COLLECTOR_URL: {e}");
            std::process::exit(2);
        }
        None => None,
    };

    let mut count = 0;
    loop {
        count += 1;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let line = heartbeat(time, count);
        println!("{line}");
        if let Some(url) = &collector {
            if let Err(e) = report::post(url, &line, Duration::from_secs(2)) {
                eprintln!("app: collector: {e}");
            }
        }
        if once {
            return;
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn heartbeat_is_one_json_object() {
        let line = super::heartbeat(1700000000, 3);
        assert!(line.starts_with(r#"{"app":"app","version":""#));
        assert!(line.ends_with(r#""time":1700000000,"count":3}"#));
    }
}
