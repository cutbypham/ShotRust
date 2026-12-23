use serde::Deserialize;
use std::sync::mpsc::{self, Receiver};
use std::thread;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_URL: &str = "https://github.com/cutbypham/ShotRust/releases";
const LATEST_API_URL: &str = "https://api.github.com/repos/cutbypham/ShotRust/releases/latest";

#[derive(Debug, Clone)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        url: String,
    },
    Error(String),
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
}

pub fn check_in_background() -> Receiver<UpdateStatus> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = fetch_latest_release();
        let _ = tx.send(result);
    });
    rx
}

fn fetch_latest_release() -> UpdateStatus {
    let user_agent = format!("ShotRust/{CURRENT_VERSION}");
    let mut response = match ureq::get(LATEST_API_URL)
        .header("User-Agent", &user_agent)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(resp) => resp,
        Err(e) => return UpdateStatus::Error(format!("Update check failed: {e}")),
    };

    let release: GitHubRelease = match response.body_mut().read_json() {
        Ok(data) => data,
        Err(e) => return UpdateStatus::Error(format!("Invalid release data: {e}")),
    };

    let remote = release.tag_name.trim().trim_start_matches('v');
    if is_newer(remote, CURRENT_VERSION) {
        UpdateStatus::Available {
            version: remote.to_string(),
            url: release.html_url,
        }
    } else {
        UpdateStatus::UpToDate
    }
}

fn is_newer(remote: &str, local: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };

    let r = parse(remote);
    let l = parse(local);
    let len = r.len().max(l.len());
    for i in 0..len {
        let rv = *r.get(i).unwrap_or(&0);
        let lv = *l.get(i).unwrap_or(&0);
        if rv != lv {
            return rv > lv;
        }
    }
    false
}
