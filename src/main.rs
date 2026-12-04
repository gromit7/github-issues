#![windows_subsystem = "windows"]

mod github;
mod update;
mod window;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--install-update") {
        std::process::exit(update::install(&args[1..]).map_or(1, |_| 0));
    }
    if let [flag, path] = args.as_slice() {
        if flag == "--cleanup-update" {
            update::cleanup(path.into());
        }
    }
    if matches!(args.len(), 3 | 4) && args[0] == "--check" {
        let repo = args[1].to_string_lossy();
        let auth = args.get(3).is_some_and(|arg| arg == "--authenticated");
        let result = github::issues(&repo, false, auth).and_then(|issues| {
            let comments = if let Some(issue) = issues.first() {
                github::comments(&issue.repo(), issue.number, auth)?.len()
            } else {
                0
            };
            Ok((issues.len(), comments))
        });
        let report = result.as_ref().map_or_else(
            |error| error.clone(),
            |(issues, comments)| format!("OK: {issues} issues, {comments} comments on first issue"),
        );
        let written = std::fs::write(&args[2], report).is_ok();
        std::process::exit(if written && result.is_ok() { 0 } else { 1 });
    }
    if let [flag, report] = args.as_slice() {
        if flag == "--check-update" {
            let result = update::available();
            let message = result.as_ref().map_or_else(
                |error| error.clone(),
                |release| {
                    release
                        .as_ref()
                        .map_or("OK: current", |value| value.tag_name.as_str())
                        .to_owned()
                },
            );
            let written = std::fs::write(report, message).is_ok();
            std::process::exit(if written && result.is_ok() { 0 } else { 1 });
        }
    }
    if let Err(error) = window::open() {
        window::show_error(&error.to_string());
    }
}
