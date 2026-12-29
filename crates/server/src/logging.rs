//! What may go into the server's log. It ends up in the system journal, so it
//! says what happened to which session, tab or account and how many bytes came,
//! never what people and agents write to each other, and no secret. That goes
//! for errors too: a parser's own text quotes the value it stumbled over.

use axum::http::Request;
use tracing_subscriber::EnvFilter;

/// Two libraries write contents to their trace logs: the WebSocket library
/// every whole message, and axum why it refused a request's body, which quotes
/// it. A broad `RUST_LOG=trace` must not put those in the server's log.
pub(crate) fn without_message_contents(filter: EnvFilter) -> EnvFilter {
    ["tungstenite=info", "axum::rejection=info"]
        .into_iter()
        .fold(filter, |filter, cap| {
            filter.add_directive(cap.parse().expect("a valid directive"))
        })
}

/// The request log's span, as `tower_http` makes it, except for what can be
/// secret in an address: its query, and the token of an invitation link.
pub(crate) fn request_span<B>(request: &Request<B>) -> tracing::Span {
    tracing::debug_span!(
        // Its own target, so that a filter for `tower_http` still means both.
        target: "tower_http::trace::make_span",
        "request",
        method = %request.method(),
        uri = %loggable_path(request.uri().path()),
        version = ?request.version(),
    )
}

fn loggable_path(path: &str) -> String {
    let mut after_links = false;
    path.split('/')
        .map(|part| {
            let secret = after_links && !part.is_empty();
            after_links = part == "invitation-links" || (after_links && part.is_empty());
            if secret {
                "[token]"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Which repository an address names. An address typed by a person can hold a
/// login, also where it is not a well-formed URL.
pub(crate) fn repository(git_remote: &str) -> String {
    let remote = crate::routes::project_join::canonical_git_remote(git_remote);
    let remote = remote
        .rsplit_once('@')
        .map_or(remote.as_str(), |(_, rest)| rest);
    remote.split(['?', '#']).next().unwrap_or("").to_string()
}

/// Where a text could not be parsed. The error's own text can quote a value of
/// it: a message, a role, a name or a one-time sign-in code.
pub(crate) fn parse_error_position(error: &serde_json::Error) -> String {
    let kind = match error.classify() {
        serde_json::error::Category::Io => "read",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "end of input",
    };
    // A value that does not fit a frame's type is found after the text was
    // read, and serde then knows no position.
    if error.line() == 0 {
        return format!("{kind} error");
    }
    format!(
        "{kind} error at line {} column {}",
        error.line(),
        error.column()
    )
}

/// An error's text, or only the position where parsing something stored or
/// received failed.
pub(crate) fn error_text(error: &anyhow::Error) -> String {
    match error.downcast_ref::<serde_json::Error>() {
        Some(error) => parse_error_position(error),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invitation_token_is_not_part_of_a_logged_path() {
        for (path, logged) in [
            ("/", "/"),
            ("/projects/tasks", "/projects/tasks"),
            (
                "/cluster/invitation-links/s3cret",
                "/cluster/invitation-links/[token]",
            ),
            (
                "/cluster/invitation-links/s3cret/accept",
                "/cluster/invitation-links/[token]/accept",
            ),
            (
                "/cluster/invitation-links//s3cret",
                "/cluster/invitation-links//[token]",
            ),
        ] {
            assert_eq!(loggable_path(path), logged);
        }
    }

    #[test]
    fn a_repository_is_logged_without_a_login() {
        for address in [
            "https://github.com/owner/repo.git",
            "https://person:s3cret@github.com/owner/repo.git",
            "https://s3cret@github.com/owner/repo",
            "person:s3cret@github.com/owner/repo",
            "https:/person:s3cret@github.com/owner/repo",
            "https://github.com/owner/repo?access_token=s3cret",
            "git@github.com:owner/repo.git",
        ] {
            assert_eq!(repository(address), "github.com/owner/repo", "{address}");
        }
    }

    #[test]
    fn a_parse_error_is_a_position_and_any_other_error_its_own_text() {
        let parse = serde_json::from_str::<Vec<u32>>("[\"a role\"]").unwrap_err();
        assert!(parse.to_string().contains("a role"));
        let position = "data error at line 1 column 9";
        assert_eq!(error_text(&parse.into()), position);
        let parse = serde_json::from_str::<Vec<u32>>("[\"a role\"]").unwrap_err();
        let wrapped = anyhow::Error::from(parse).context("could not read the tabs");
        assert_eq!(error_text(&wrapped), position);
        assert_eq!(
            error_text(&anyhow::anyhow!("job_not_found")),
            "job_not_found"
        );
    }
}
