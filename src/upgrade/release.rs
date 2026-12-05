//! The latest release on GitHub, fetched with `curl` so HemLock needs no
//! HTTP or TLS crate.

use super::plan::Version;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::process::Command;

const API: &str = "https://api.github.com/repos/SurajAdsul/hemlock-rex/releases/latest";

pub fn latest() -> Result<Version> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            // With -f curl prints no body on an HTTP error, but still prints
            // this, so the status is always the last line.
            "-w",
            "\n%{http_code}",
            API,
        ])
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!(
                "hemlock upgrade needs curl to ask GitHub for the latest release, and curl isn't on PATH"
            )
        }
        Err(e) => return Err(e).context("running curl"),
    };
    read_reply(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

/// Reads curl's output: the body, a newline, then the HTTP status.
fn read_reply(stdout: &str, stderr: &str) -> Result<Version> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
    }
    let (body, status) = stdout.rsplit_once('\n').unwrap_or(("", stdout));
    match status.trim() {
        "200" => {
            let release: Release = serde_json::from_str(body)
                .context("GitHub's reply about the latest release isn't the JSON it documents")?;
            release
                .tag_name
                .parse()
                .context("the latest release's tag isn't a version")
        }
        "404" => bail!("SurajAdsul/hemlock-rex has no published release on GitHub yet"),
        "403" | "429" => bail!(
            "GitHub refused the request (HTTP {}), most likely its hourly API rate limit for your address; try again later",
            status.trim()
        ),
        "000" | "" => {
            // `curl: (6) Could not resolve host: …` → `Could not resolve host: …`.
            let why = stderr.trim().trim_start_matches("curl: ");
            let why = why
                .strip_prefix('(')
                .and_then(|rest| rest.split_once(") "))
                .map_or(why, |(_, message)| message);
            bail!("couldn't reach GitHub to check for a release ({why}); check your connection")
        }
        other => bail!("GitHub answered HTTP {other} when asked for the latest release"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(stdout: &str, stderr: &str) -> String {
        format!("{:#}", read_reply(stdout, stderr).unwrap_err())
    }

    #[test]
    fn a_release_reply_gives_its_tag_as_a_version() {
        let reply = "{\"tag_name\":\"v0.1.2\",\"name\":\"0.1.2\"}\n200";
        assert_eq!(read_reply(reply, "").unwrap(), "0.1.2".parse().unwrap());
    }

    #[test]
    fn each_failure_is_one_clear_sentence() {
        assert!(
            err("\n404", "curl: (56) The requested URL returned error: 404")
                .contains("no published release")
        );
        assert!(err("\n403", "").contains("rate limit"));
        assert!(err("\n429", "").contains("rate limit"));
        let offline = err(
            "\n000",
            "curl: (6) Could not resolve host: api.github.com\n",
        );
        assert!(
            offline.contains("couldn't reach GitHub")
                && offline.contains("(Could not resolve host: api.github.com)"),
            "{offline}"
        );
        assert!(err("\n502", "").contains("HTTP 502"));
        assert!(err("{\"tag_name\":\"nightly\"}\n200", "").contains("isn't a version"));
        assert!(err("<html>\n200", "").contains("isn't the JSON"));
    }
}
