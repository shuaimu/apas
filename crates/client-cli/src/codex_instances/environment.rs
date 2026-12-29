//! What a process keeps of the environment of an instance tab that it was
//! started from (Decision 7 of the design).
//!
//! A tab on an instance runs with that instance's `CODEX_HOME`. Whatever is
//! started in the tab inherits it, and a daemon would then take that person's
//! login for the machine's Default: for new tabs, headless panes and
//! summaries, and beyond what a sign-out counts or ends. The same comes from a
//! project's tmux server, which gives its pane hosts the environment it was
//! started with, perhaps by such a daemon.

use std::ffi::OsString;
use std::path::Path;

use shared::is_codex_instance_id;

/// Where Codex keeps its login and state, and where APAS looks for the login
/// (`usage`). Each is dropped only when it leads into an instance.
const PLACES: [&str; 3] = ["CODEX_HOME", "CODEX_SQLITE_HOME", "CODEX_AUTH_FILE"];
/// A tab on an instance has these, too. They are nobody's own then.
const TOKENS: [&str; 2] = ["CODEX_ACCESS_TOKEN", "CODEX_API_KEY"];

/// Give up an instance that this process has only inherited. Whether there was
/// one. Call it while the process has one thread, before anything else.
///
/// A `CODEX_HOME` that the owner set to a place of their own stays.
pub(crate) fn leave_inherited_instance() -> bool {
    let inherited = inherited(|name| std::env::var_os(name));
    for name in &inherited {
        std::env::remove_var(name);
    }
    !inherited.is_empty()
}

fn inherited(value: impl Fn(&str) -> Option<OsString>) -> Vec<&'static str> {
    let mut names: Vec<_> = PLACES
        .into_iter()
        .filter(|name| value(name).is_some_and(|path| leads_into_an_instance(Path::new(&path))))
        .collect();
    if !names.is_empty() {
        names.extend(TOKENS.into_iter().filter(|name| value(name).is_some()));
    }
    names
}

/// By its form, `codex/<id>/home` or `/sqlite`, and not by looking for the
/// instance: it can be deleted by now, or be in the root of another
/// configuration directory.
fn leads_into_an_instance(path: &Path) -> bool {
    let has_the_form = |path: &Path| {
        let names: Vec<_> = path
            .iter()
            .map(|name| name.to_str().unwrap_or_default())
            .collect();
        names.windows(3).any(|names| {
            names[0] == super::storage::ROOT
                && is_codex_instance_id(names[1])
                && matches!(names[2], "home" | "sqlite")
        })
    };
    has_the_form(path) || path.canonicalize().is_ok_and(|path| has_the_form(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dropped(environment: &[(&str, &str)]) -> Vec<&'static str> {
        inherited(|name| {
            let found = environment.iter().find(|(other, _)| *other == name);
            found.map(|(_, value)| value.into())
        })
    }

    #[test]
    fn only_what_leads_into_an_instance_is_given_up() {
        let instance = "/var/lib/apas/users/1000/codex/0123456789ab";
        let (home, sqlite) = (format!("{instance}/home"), format!("{instance}/sqlite"));
        // Exactly what a tab on an instance has.
        assert_eq!(
            dropped(&[
                ("CODEX_HOME", &home),
                ("CODEX_SQLITE_HOME", &sqlite),
                ("CODEX_ACCESS_TOKEN", ""),
                ("CODEX_API_KEY", ""),
                ("OPENAI_API_KEY", "the owner's"),
            ]),
            [
                "CODEX_HOME",
                "CODEX_SQLITE_HOME",
                "CODEX_ACCESS_TOKEN",
                "CODEX_API_KEY"
            ]
        );
        // One of them can have been set again on the way.
        assert_eq!(
            dropped(&[
                ("CODEX_HOME", "/home/me/.codex"),
                ("CODEX_SQLITE_HOME", &sqlite),
                ("CODEX_AUTH_FILE", &format!("{home}/auth.json")),
                ("CODEX_API_KEY", ""),
            ]),
            ["CODEX_SQLITE_HOME", "CODEX_AUTH_FILE", "CODEX_API_KEY"]
        );
        // The owner's own, also when they look a little like it.
        for own in [
            "/home/me/.codex",
            "/srv/codex/team/home",
            "/srv/codex/0123456789ab",
            "/srv/codex/0123456789ab/homes",
            "/srv/other/0123456789ab/home",
            "",
        ] {
            assert!(
                dropped(&[
                    ("CODEX_HOME", own),
                    ("CODEX_SQLITE_HOME", "/var/tmp/apas-codex-sqlite-1000"),
                    ("CODEX_ACCESS_TOKEN", "the owner's"),
                ])
                .is_empty(),
                "{own}"
            );
        }
    }

    #[test]
    fn a_link_to_an_instance_is_given_up_too() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("codex/0123456789ab/home");
        std::fs::create_dir_all(&home).unwrap();
        let link = directory.path().join("short");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let link = link.to_str().unwrap();
        assert_eq!(dropped(&[("CODEX_HOME", link)]), ["CODEX_HOME"]);
    }
}
