//! Named Codex instances: several Codex logins on one machine.
//!
//! A *Codex instance* is a Codex home of its own on one machine's local disk,
//! with its own login, settings and conversations. It is not a *project
//! instance*, which is one machine's runtime of a project. The machine's
//! ordinary Codex login is "Default": it is never listed here, has no id, and
//! nothing about it changes. The design record is
//! `openspec/changes/add-named-codex-instances/`.
//!
//! The machine's daemon owns the list and reports all of it after each
//! registration and after each change. The server keeps the last report in
//! memory and shows each person their own [`CodexInstancesView`] of it.
//!
//! **No credential is in any type here.** What does pass through the server
//! is a sign-in's link and one-time code ([`CodexDeviceCode`]), which goes to
//! the person who asked for it and to nobody else. Log ids only: a frame of
//! this family can carry a code, a name or an email.

use std::fmt;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::UsageLimits;

/// Negotiated separately by three peers.
///
/// A **daemon** advertises it in `DaemonToServer::Register`, unless its
/// machine id comes from the configuration, because such an id does not
/// identify one machine. The server echoes it in `ServerToDaemon::Registered`.
/// A daemon that does not see it echoed sends no
/// `DaemonToServer::CodexInstances` and no `CodexInstanceReceipt`, and the
/// server sends `ServerToDaemon::CodexInstance` only to a daemon that
/// advertised it.
///
/// A **project instance** (CLI) advertises it when it starts a tab on the
/// instance in `PaneConfig::codex_instance`. The server sends a tab with an
/// instance only to such a CLI: an older one ignores the field and would
/// spend the machine owner's login.
///
/// A **viewer** advertises it in `Authenticate.capabilities` to receive
/// `ServerToWeb::CodexInstances` and `CodexInstanceReceipt`. A viewer that
/// does not see it echoed in `Authenticated.negotiated_capabilities` offers
/// Default only. Older native builds drop their socket on a frame type their
/// bundled schema lacks, which is why the gate exists.
pub const CODEX_INSTANCES_CAPABILITY: &str = "codex_instances_v1";

/// Most named instances one machine keeps.
pub const CODEX_INSTANCES_MAX: usize = 20;
/// Longest name of an instance, in characters after trimming.
pub const CODEX_INSTANCE_NAME_MAX_CHARS: usize = 40;
/// The version of the notice a person reads before signing in. The web sends
/// the version it showed and the server refuses any other, so a page from
/// before a change of the text cannot skip it. Change the text in the web and
/// this number together.
pub const CODEX_SIGN_IN_NOTICE_VERSION: u32 = 1;
/// What the link of a sign-in must start with. The daemon, the server and the
/// web each refuse any other link.
pub const CODEX_VERIFICATION_URL_PREFIX: &str = "https://auth.openai.com/";

/// Length of an instance id: 12 lowercase hexadecimal characters.
const CODEX_INSTANCE_ID_LEN: usize = 12;

/// Whether `id` has the form of an instance id, `^[0-9a-f]{12}$`. Check it
/// before the id is joined to a path. It does not say that such an instance
/// exists.
pub fn is_codex_instance_id(id: &str) -> bool {
    id.len() == CODEX_INSTANCE_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The name to store for what a person typed, trimmed, or why it is refused.
/// The text is shown to that person. A name has 1 to
/// [`CODEX_INSTANCE_NAME_MAX_CHARS`] characters, no control characters, and is
/// not "Default" in any case.
///
/// The server and the daemon both call it. Names are also unique on a machine
/// ignoring case, which only the daemon decides, under its lock.
pub fn normalize_codex_instance_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the Codex login a name.".into());
    }
    if name.chars().count() > CODEX_INSTANCE_NAME_MAX_CHARS {
        return Err(format!(
            "A Codex login's name is at most {CODEX_INSTANCE_NAME_MAX_CHARS} characters."
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("A Codex login's name cannot contain control characters.".into());
    }
    if name.to_lowercase() == "default" {
        return Err(
            "\"Default\" is the name of the machine's own Codex login. Choose another name.".into(),
        );
    }
    Ok(name.to_string())
}

/// One change to a machine's Codex instances
/// (`WebToServer::ChangeCodexInstance.action`). The server decides who may ask
/// for each; the daemon checks it again against its list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexInstanceAction {
    /// Add a signed-out instance. The receipt carries its id.
    Add {
        name: String,
    },
    Rename {
        instance_id: String,
        name: String,
    },
    /// Sign out, then remove the instance's directory.
    Delete {
        instance_id: String,
    },
    /// Start a device-code sign-in on a signed-out instance.
    SignIn {
        instance_id: String,
        /// The version of the sign-in notice the person was shown
        /// ([`CODEX_SIGN_IN_NOTICE_VERSION`]).
        notice: u32,
    },
    CancelSignIn {
        instance_id: String,
    },
    /// End the instance's tabs on this machine and remove its login.
    SignOut {
        instance_id: String,
    },
}

/// One request to a daemon (`ServerToDaemon::CodexInstance`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexInstanceCommand {
    /// Correlates the daemon's `CodexInstanceReceipt`. The daemon answers a
    /// repeated id with its first answer, so the server must not pass on an id
    /// that another person's request may also carry.
    pub request_id: String,
    /// The authenticated account that asked. Absent when the server itself
    /// signs a login out or cancels a sign-in because its person lost access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<Uuid>,
    pub action: CodexInstanceAction,
}

/// Whether an instance has a login. It says that a login is stored on the
/// machine, not that OpenAI still accepts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodexSignInState {
    SignedOut,
    SignedIn,
    /// A state a newer peer added. Treat it as not usable.
    #[serde(other)]
    Unknown,
}

/// The ChatGPT account of a login, as Codex reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexAccountLabel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// Every named instance of a machine, as its daemon reports it
/// (`DaemonToServer::CodexInstances`). Always the whole list, never a delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CodexMachineReport {
    /// Why this machine cannot keep instances, such as no private local
    /// storage. Shown as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    /// Required: a report without a list is not an empty list. An entry this
    /// build cannot parse is dropped, not the report.
    #[serde(deserialize_with = "lenient_list")]
    pub instances: Vec<CodexInstanceReport>,
}

/// One instance in a [`CodexMachineReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CodexInstanceReport {
    pub instance_id: String,
    pub name: String,
    pub state: CodexSignInState,
    /// The APAS account that signed in. Absent when signed out, and for a
    /// login that appeared without APAS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_by: Option<Uuid>,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<CodexAccountLabel>,
    /// The sign-in under way, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<CodexPendingSignIn>,
    /// Why the last sign-in failed. Only the person who started it is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CodexSignInFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<UsageLimits>,
    /// Tabs whose process runs on this instance now, in every project on the
    /// machine.
    pub running_tabs: u32,
}

/// A sign-in under way, in a daemon's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexPendingSignIn {
    pub requested_by: Uuid,
    /// Absent until Codex has answered with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodexDeviceCode>,
}

/// OpenAI's page and the one-time code to type there. It is for the person who
/// started the sign-in alone, and is kept in memory only. `Debug` is written
/// by hand so that no log line can show it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexDeviceCode {
    /// Starts with [`CODEX_VERIFICATION_URL_PREFIX`]; anything else is refused.
    pub verification_url: String,
    pub user_code: String,
    /// RFC 3339 in UTC.
    pub expires_at: String,
}

impl fmt::Debug for CodexDeviceCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

/// A sign-in that did not succeed, in a daemon's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexSignInFailure {
    pub requested_by: Uuid,
    /// Shown to that person as it is.
    pub message: String,
}

/// One machine's Codex instances as one person may see them
/// (`ServerToWeb::CodexInstances`). Always complete: it replaces the view the
/// client had for that machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CodexInstancesView {
    /// False when the person's access to this machine ended. The list is then
    /// empty and the client drops what it had.
    pub accessible: bool,
    /// The machine's daemon is connected. While it is not, the list is the
    /// last one it reported and every change is refused.
    pub online: bool,
    /// The daemon has [`CODEX_INSTANCES_CAPABILITY`]. False for an older one,
    /// which offers Default only.
    pub supported: bool,
    /// The viewer owns the machine.
    pub is_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_email: Option<String>,
    /// See [`CodexMachineReport::unavailable_reason`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub can_add: bool,
    /// An entry this build cannot parse is dropped, not the view.
    #[serde(deserialize_with = "lenient_list")]
    pub instances: Vec<CodexInstanceView>,
}

/// One instance in a [`CodexInstancesView`]. The `can_` flags are what the
/// server would allow this person now. They decide which controls are shown;
/// the server decides every request again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CodexInstanceView {
    pub instance_id: String,
    pub name: String,
    pub state: CodexSignInState,
    /// The APAS email of the person who signed in. Absent when signed out, and
    /// when that person is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_by_email: Option<String>,
    pub signed_in_by_me: bool,
    /// RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<CodexAccountLabel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<UsageLimits>,
    pub running_tabs: u32,
    /// A sign-in is under way, started by this person or by someone else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_in: Option<CodexSigningIn>,
    /// Why this person's own last sign-in failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub can_sign_in: bool,
    pub can_cancel: bool,
    pub can_sign_out: bool,
    pub can_rename: bool,
    pub can_delete: bool,
}

/// A sign-in under way, as one person may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexSigningIn {
    /// This person started it.
    pub mine: bool,
    /// Filled only for the person who started this sign-in, once Codex has
    /// answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodexDeviceCode>,
}

/// Reads a list and leaves out each entry that does not parse, so that one
/// entry from a newer peer does not cost the whole frame.
fn lenient_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let entries = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        all_tab_types, supported_launch_profiles, DaemonToServer, PaneConfig, ServerToDaemon,
        ServerToWeb, UsageLimitWindow, WebToServer,
    };
    use serde_json::json;

    const ID: &str = "0123456789ab";
    const OTHER_ID: &str = "ba9876543210";

    fn code() -> CodexDeviceCode {
        CodexDeviceCode {
            verification_url: "https://auth.openai.com/codex/device".into(),
            user_code: "WXYZ-12345".into(),
            expires_at: "2026-12-28T18:15:00Z".into(),
        }
    }

    fn report(instance_id: &str) -> CodexInstanceReport {
        CodexInstanceReport {
            instance_id: instance_id.into(),
            name: "Shared".into(),
            state: CodexSignInState::SignedOut,
            signed_in_by: None,
            signed_in_at: None,
            account: None,
            pending: None,
            failure: None,
            limits: None,
            running_tabs: 0,
        }
    }

    fn view(instance_id: &str) -> CodexInstanceView {
        CodexInstanceView {
            instance_id: instance_id.into(),
            name: "Shared".into(),
            state: CodexSignInState::SignedOut,
            signed_in_by_email: None,
            signed_in_by_me: false,
            signed_in_at: None,
            account: None,
            limits: None,
            running_tabs: 0,
            signing_in: None,
            failure: None,
            can_sign_in: true,
            can_cancel: false,
            can_sign_out: false,
            can_rename: false,
            can_delete: false,
        }
    }

    #[test]
    fn the_wire_constants_are_stable() {
        assert_eq!(CODEX_INSTANCES_CAPABILITY, "codex_instances_v1");
        assert_eq!(CODEX_INSTANCES_MAX, 20);
        assert_eq!(CODEX_SIGN_IN_NOTICE_VERSION, 1);
        // The slash ends the host, so another host cannot start with it.
        assert_eq!(CODEX_VERIFICATION_URL_PREFIX, "https://auth.openai.com/");
        assert!(code()
            .verification_url
            .starts_with(CODEX_VERIFICATION_URL_PREFIX));
        assert!(!"https://auth.openai.com.example.org/codex/device"
            .starts_with(CODEX_VERIFICATION_URL_PREFIX));
    }

    #[test]
    fn a_name_is_trimmed_and_counted_in_characters() {
        assert_eq!(
            normalize_codex_instance_name("  Team login \n"),
            Ok("Team login".to_string())
        );
        let longest = "n".repeat(CODEX_INSTANCE_NAME_MAX_CHARS);
        assert_eq!(longest.len(), 40);
        assert_eq!(normalize_codex_instance_name(&longest), Ok(longest.clone()));
        assert_eq!(
            normalize_codex_instance_name(&format!("  {longest}  ")),
            Ok(longest.clone())
        );
        // Characters, not bytes.
        let accented = "é".repeat(CODEX_INSTANCE_NAME_MAX_CHARS);
        assert_eq!(normalize_codex_instance_name(&accented), Ok(accented));
        for name in ["Default 2", "My default", "defaults"] {
            assert_eq!(normalize_codex_instance_name(name), Ok(name.to_string()));
        }
    }

    #[test]
    fn each_name_rule_refuses_with_a_reason() {
        for name in ["", "   ", "\n\t"] {
            assert_eq!(
                normalize_codex_instance_name(name),
                Err("Give the Codex login a name.".to_string()),
                "{name:?}"
            );
        }
        for name in ["n".repeat(41), "é".repeat(41)] {
            assert_eq!(
                normalize_codex_instance_name(&name),
                Err("A Codex login's name is at most 40 characters.".to_string())
            );
        }
        for name in [
            "Two\nlines",
            "Tab\there",
            "Bell\u{7}",
            "C1\u{85}name",
            "Del\u{7f}",
        ] {
            assert_eq!(
                normalize_codex_instance_name(name),
                Err("A Codex login's name cannot contain control characters.".to_string()),
                "{name:?}"
            );
        }
        for name in ["Default", "default", "DEFAULT", "  dEfAuLt "] {
            assert_eq!(
                normalize_codex_instance_name(name),
                Err(
                    "\"Default\" is the name of the machine's own Codex login. Choose another name."
                        .to_string()
                ),
                "{name:?}"
            );
        }
    }

    #[test]
    fn an_id_is_twelve_lowercase_hex_characters_and_never_a_path() {
        for id in [ID, OTHER_ID, "000000000000", "ffffffffffff"] {
            assert!(is_codex_instance_id(id), "{id}");
        }
        for id in [
            "",
            "0123456789a",
            "0123456789abc",
            "0123456789AB",
            "0123456789ag",
            "../../../etc",
            "/etc/passwd0",
            "0123/56789ab",
            "0123.56789ab",
            " 123456789ab",
            "0123456789a\n",
            "0123456789ab\n",
            // 12 bytes, but not ASCII.
            "éééééab",
        ] {
            assert!(!is_codex_instance_id(id), "{id:?}");
        }
    }

    #[test]
    fn a_code_is_never_printed() {
        assert_eq!(format!("{:?}", code()), "[redacted]");
        assert_eq!(format!("{:#?}", code()), "[redacted]");
        // Nor by anything that carries one, up to the frames.
        let mut reported = report(ID);
        reported.pending = Some(CodexPendingSignIn {
            requested_by: Uuid::new_v4(),
            code: Some(code()),
        });
        let mut viewed = view(ID);
        viewed.signing_in = Some(CodexSigningIn {
            mine: true,
            code: Some(code()),
        });
        let from_daemon = DaemonToServer::CodexInstances {
            report: Box::new(CodexMachineReport {
                unavailable_reason: None,
                instances: vec![reported],
            }),
        };
        let to_viewer = ServerToWeb::CodexInstances {
            machine_id: Uuid::new_v4(),
            view: Box::new(CodexInstancesView {
                accessible: true,
                online: true,
                supported: true,
                is_owner: false,
                owner_email: None,
                unavailable_reason: None,
                can_add: false,
                instances: vec![viewed],
            }),
        };
        for printed in [format!("{from_daemon:?}"), format!("{to_viewer:#?}")] {
            assert!(printed.contains("[redacted]"), "{printed}");
            for secret in ["WXYZ-12345", "auth.openai.com", "2026-12-28T18:15:00Z"] {
                assert!(!printed.contains(secret), "{secret} in {printed}");
            }
        }
        // It is still sent.
        assert_eq!(
            serde_json::to_value(code()).unwrap(),
            json!({
                "verification_url": "https://auth.openai.com/codex/device",
                "user_code": "WXYZ-12345",
                "expires_at": "2026-12-28T18:15:00Z",
            })
        );
    }

    #[test]
    fn an_unknown_state_reads_as_unknown() {
        for (wire, state) in [
            ("signed_out", CodexSignInState::SignedOut),
            ("signed_in", CodexSignInState::SignedIn),
            ("unknown", CodexSignInState::Unknown),
            ("expired", CodexSignInState::Unknown),
            ("", CodexSignInState::Unknown),
        ] {
            assert_eq!(
                serde_json::from_value::<CodexSignInState>(json!(wire)).unwrap(),
                state,
                "{wire:?}"
            );
        }
        for (state, wire) in [
            (CodexSignInState::SignedOut, "signed_out"),
            (CodexSignInState::SignedIn, "signed_in"),
            (CodexSignInState::Unknown, "unknown"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), json!(wire));
        }
    }

    #[test]
    fn a_malformed_instance_is_dropped_and_the_rest_of_the_frame_kept() {
        let good = |id: &str| serde_json::to_value(report(id)).unwrap();
        let mut newer = good(OTHER_ID);
        newer["state"] = json!("expired");
        newer["added_later"] = json!({ "anything": true });
        let mut no_name = good("aaaaaaaaaaaa");
        no_name.as_object_mut().unwrap().remove("name");
        let frame: DaemonToServer = serde_json::from_value(json!({
            "type": "codex_instances",
            "report": {
                "instances": [good(ID), no_name, "not an instance", null, newer],
            },
        }))
        .unwrap();
        let DaemonToServer::CodexInstances { report } = frame else {
            panic!("expected CodexInstances");
        };
        assert_eq!(
            report
                .instances
                .iter()
                .map(|instance| (instance.instance_id.as_str(), instance.state))
                .collect::<Vec<_>>(),
            [
                (ID, CodexSignInState::SignedOut),
                (OTHER_ID, CodexSignInState::Unknown)
            ]
        );

        let mut bad_flag = serde_json::to_value(view("aaaaaaaaaaaa")).unwrap();
        bad_flag["can_sign_out"] = json!("yes");
        let frame: ServerToWeb = serde_json::from_value(json!({
            "type": "codex_instances",
            "machine_id": Uuid::new_v4(),
            "view": {
                "accessible": true,
                "online": true,
                "supported": true,
                "is_owner": false,
                "can_add": false,
                "instances": [bad_flag, view(ID)],
            },
        }))
        .unwrap();
        let ServerToWeb::CodexInstances { view: shown, .. } = frame else {
            panic!("expected CodexInstances");
        };
        assert_eq!(shown.instances, [view(ID)]);
    }

    /// "The machine has none" and "the machine did not say" must stay apart: a
    /// report that lost its list must not clear the one the server holds.
    #[test]
    fn a_report_without_a_list_is_not_an_empty_list() {
        assert!(serde_json::from_value::<CodexMachineReport>(json!({})).is_err());
        assert!(
            serde_json::from_value::<CodexMachineReport>(json!({ "instances": null })).is_err()
        );
        let none: CodexMachineReport = serde_json::from_value(json!({ "instances": [] })).unwrap();
        assert!(none.instances.is_empty());
        assert_eq!(
            serde_json::to_value(none).unwrap(),
            json!({ "instances": [] })
        );
    }

    #[test]
    fn a_report_round_trips_with_every_field() {
        let person = Uuid::new_v4();
        let full = CodexMachineReport {
            unavailable_reason: Some("zoo-006 has no private local storage.".into()),
            instances: vec![CodexInstanceReport {
                state: CodexSignInState::SignedIn,
                signed_in_by: Some(person),
                signed_in_at: Some("2026-12-28T17:00:00Z".into()),
                account: Some(CodexAccountLabel {
                    email: Some("person@example.com".into()),
                    plan: Some("plus".into()),
                }),
                pending: Some(CodexPendingSignIn {
                    requested_by: person,
                    code: Some(code()),
                }),
                failure: Some(CodexSignInFailure {
                    requested_by: person,
                    message: "The code expired.".into(),
                }),
                limits: Some(UsageLimits {
                    five_hour: Some(UsageLimitWindow {
                        utilization: 0.4,
                        resets_at: None,
                    }),
                    seven_day: None,
                    fetched_at: None,
                    usage_limited: None,
                }),
                running_tabs: 2,
                ..report(ID)
            }],
        };
        let wire = serde_json::to_value(&full).unwrap();
        assert_eq!(
            serde_json::from_value::<CodexMachineReport>(wire).unwrap(),
            full
        );
        // A signed-out instance carries nothing about a person.
        assert_eq!(
            serde_json::to_value(report(ID)).unwrap(),
            json!({
                "instance_id": ID,
                "name": "Shared",
                "state": "signed_out",
                "running_tabs": 0,
            })
        );
    }

    #[test]
    fn an_action_keeps_its_wire_shape() {
        let id = || ID.to_string();
        for (action, wire) in [
            (
                CodexInstanceAction::Add {
                    name: "Shared".into(),
                },
                json!({ "type": "add", "name": "Shared" }),
            ),
            (
                CodexInstanceAction::Rename {
                    instance_id: id(),
                    name: "Team".into(),
                },
                json!({ "type": "rename", "instance_id": ID, "name": "Team" }),
            ),
            (
                CodexInstanceAction::Delete { instance_id: id() },
                json!({ "type": "delete", "instance_id": ID }),
            ),
            (
                CodexInstanceAction::SignIn {
                    instance_id: id(),
                    notice: 1,
                },
                json!({ "type": "sign_in", "instance_id": ID, "notice": 1 }),
            ),
            (
                CodexInstanceAction::CancelSignIn { instance_id: id() },
                json!({ "type": "cancel_sign_in", "instance_id": ID }),
            ),
            (
                CodexInstanceAction::SignOut { instance_id: id() },
                json!({ "type": "sign_out", "instance_id": ID }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&action).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<CodexInstanceAction>(wire).unwrap(),
                action
            );
        }
        // A sign-in says which notice was shown.
        assert!(serde_json::from_value::<CodexInstanceAction>(
            json!({ "type": "sign_in", "instance_id": ID })
        )
        .is_err());
        assert!(serde_json::from_value::<CodexInstanceAction>(
            json!({ "type": "sign_in_with_token", "instance_id": ID })
        )
        .is_err());
    }

    /// Both the frame and the action inside it are tagged `type`; the action
    /// must stay a value of its own.
    #[test]
    fn the_frames_keep_their_wire_shape() {
        let machine_id = Uuid::new_v4();
        let person = Uuid::new_v4();
        let sign_out = CodexInstanceAction::SignOut {
            instance_id: ID.into(),
        };
        let request = json!({
            "type": "change_codex_instance",
            "machine_id": machine_id,
            "request_id": "codex-1",
            "action": { "type": "sign_out", "instance_id": ID },
        });
        let parsed: WebToServer = serde_json::from_value(request.clone()).unwrap();
        assert!(matches!(
            &parsed,
            WebToServer::ChangeCodexInstance { session_id: None, action, .. }
                if *action == sign_out
        ));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), request);

        let command = |requested_by| ServerToDaemon::CodexInstance {
            command: Box::new(CodexInstanceCommand {
                request_id: "server-1".into(),
                requested_by,
                action: sign_out.clone(),
            }),
        };
        let action = json!({ "type": "sign_out", "instance_id": ID });
        assert_eq!(
            serde_json::to_value(command(Some(person))).unwrap(),
            json!({
                "type": "codex_instance",
                "command": {
                    "request_id": "server-1", "requested_by": person, "action": action,
                },
            })
        );
        // The server's own sign-out names nobody.
        assert_eq!(
            serde_json::to_value(command(None)).unwrap(),
            json!({
                "type": "codex_instance",
                "command": { "request_id": "server-1", "action": action },
            })
        );

        let receipt = DaemonToServer::CodexInstanceReceipt {
            request_id: "server-1".into(),
            accepted: true,
            reason: None,
            instance_id: Some(ID.into()),
        };
        assert_eq!(
            serde_json::to_value(receipt).unwrap(),
            json!({
                "type": "codex_instance_receipt",
                "request_id": "server-1",
                "accepted": true,
                "instance_id": ID,
            })
        );
        let receipt = ServerToWeb::CodexInstanceReceipt {
            machine_id,
            request_id: "codex-1".into(),
            accepted: false,
            reason: Some("zoo-006 is offline. Nothing was changed.".into()),
            instance_id: None,
        };
        assert_eq!(
            serde_json::to_value(receipt).unwrap(),
            json!({
                "type": "codex_instance_receipt",
                "machine_id": machine_id,
                "request_id": "codex-1",
                "accepted": false,
                "reason": "zoo-006 is offline. Nothing was changed.",
            })
        );
    }

    /// Every existing tab: no field in `.apas` or on the wire, and none added
    /// when it is written back.
    #[test]
    fn a_tab_without_an_instance_is_on_default_and_gains_no_field() {
        let mut pane = PaneConfig::defaults().remove(0);
        assert_eq!(pane.codex_instance, None);
        let value = serde_json::to_value(&pane).unwrap();
        assert!(value.get("codex_instance").is_none());
        assert_eq!(
            serde_json::from_value::<PaneConfig>(value)
                .unwrap()
                .codex_instance,
            None
        );

        pane.codex_instance = Some(ID.into());
        let value = serde_json::to_value(&pane).unwrap();
        assert_eq!(value["codex_instance"], json!(ID));
        assert_eq!(
            serde_json::from_value::<PaneConfig>(value)
                .unwrap()
                .codex_instance
                .as_deref(),
            Some(ID)
        );

        let request = json!({
            "type": "add_pane",
            "provider": "codex",
            "mode": "interactive",
            "kind": "terminal",
        });
        let parsed: WebToServer = serde_json::from_value(request.clone()).unwrap();
        assert!(matches!(
            &parsed,
            WebToServer::AddPane {
                codex_instance: None,
                ..
            }
        ));
        assert!(serde_json::to_value(&parsed)
            .unwrap()
            .get("codex_instance")
            .is_none());
    }

    /// A saved allowlist or deny list names profiles and tab types. An entry
    /// added for instances would be missing from every one of them, and would
    /// block the feature there.
    #[test]
    fn instances_add_no_launch_profile_and_no_tab_type() {
        assert_eq!(
            supported_launch_profiles()
                .iter()
                .filter(|profile| profile.key.contains("codex"))
                .map(|profile| profile.key.as_str())
                .collect::<Vec<_>>(),
            ["terminal:codex:official:default"]
        );
        assert_eq!(
            all_tab_types()
                .iter()
                .filter(|key| key.contains("codex"))
                .collect::<Vec<_>>(),
            ["terminal:codex"]
        );
    }
}
