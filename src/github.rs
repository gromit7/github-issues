use serde::Deserialize;
use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};

#[derive(Clone, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub repository_url: String,
    pub pull_request: Option<serde_json::Value>,
}

impl Issue {
    pub fn repo(&self) -> String {
        self.repository_url
            .strip_prefix("https://api.github.com/repos/")
            .unwrap_or_default()
            .to_owned()
    }
}

#[derive(Deserialize)]
pub struct Comment {
    pub user: User,
    pub body: String,
}

#[derive(Deserialize)]
pub struct User {
    pub login: String,
}

pub fn valid_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].into_iter().all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part.len() <= 100
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    })
}

pub fn download(url: &str, max_bytes: u64) -> Result<Option<Vec<u8>>, String> {
    let system = std::env::var_os("SystemRoot").ok_or("Windows SystemRoot недоступен.")?;
    let curl = PathBuf::from(system).join("System32/curl.exe");
    let output = Command::new(curl)
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "8",
            "--max-time",
            "35",
            "--retry",
            "2",
            "--retry-max-time",
            "45",
            "--max-filesize",
            &max_bytes.to_string(),
            "--user-agent",
            concat!("github-issues-desktop/", env!("CARGO_PKG_VERSION")),
            "--write-out",
            "%{http_code}",
            "--",
            url,
        ])
        .creation_flags(0x08000000)
        .output()
        .map_err(|error| error.to_string())?;
    let mut body = output.stdout;
    if body.len() < 3 {
        return Err("Не удалось получить ответ GitHub.".into());
    }
    let status = body.split_off(body.len() - 3);
    if status == b"404" {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(Some(body))
}

fn get_all<T: serde::de::DeserializeOwned>(endpoint: &str, auth: bool) -> Result<Vec<T>, String> {
    let mut items = Vec::new();
    for page in 1.. {
        let endpoint = format!("{endpoint}&per_page=100&page={page}");
        let mut batch: Vec<T> = if auth {
            let output = Command::new("gh")
                .args(["api", "--hostname", "github.com", &endpoint])
                .creation_flags(0x08000000)
                .env("GH_PROMPT_DISABLED", "1")
                .env("GH_TIMEOUT", "30")
                .output()
                .map_err(|_| "Установите GitHub CLI и выполните gh auth login.".to_string())?;
            if !output.status.success() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
            }
            serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?
        } else {
            let bytes = download(
                &format!("https://api.github.com/{endpoint}"),
                16 * 1024 * 1024,
            )?
            .ok_or(
                "Репозиторий не найден. Для закрытого репозитория включите вход через GitHub CLI.",
            )?;
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?
        };
        let last = batch.len() < 100;
        items.append(&mut batch);
        if last {
            break;
        }
    }
    Ok(items)
}

pub fn issues(repo: &str, closed: bool, auth: bool) -> Result<Vec<Issue>, String> {
    if !valid_repo(repo) {
        return Err("Некорректное имя репозитория.".into());
    }
    let state = if closed { "all" } else { "open" };
    let mut items: Vec<Issue> = get_all(&format!("repos/{repo}/issues?state={state}"), auth)?;
    items.retain(|issue| issue.pull_request.is_none());
    Ok(items)
}

pub fn comments(repo: &str, number: u64, auth: bool) -> Result<Vec<Comment>, String> {
    if !valid_repo(repo) {
        return Err("Некорректное имя репозитория.".into());
    }
    get_all(
        &format!("repos/{repo}/issues/{number}/comments?sort=created"),
        auth,
    )
}

#[cfg(test)]
mod tests {
    use super::valid_repo;

    #[test]
    fn repository_has_exactly_two_safe_path_segments() {
        assert!(valid_repo("rust-lang/cargo"));
        assert!(valid_repo("someone/some_repo.net"));
        for invalid in [
            "",
            "owner",
            "owner/repo/extra",
            "owner/..",
            "owner/A?B",
            "owner/repo%2F",
        ] {
            assert!(!valid_repo(invalid), "{invalid}");
        }
    }
}
