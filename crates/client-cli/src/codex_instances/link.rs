//! One connection to the server: the reports and answers that go over it.

use std::time::Duration;

use shared::{CodexInstanceCommand, CodexMachineReport, DaemonToServer};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::Service;

/// A sign-in or a closing project changes the report several times in a
/// moment.
const BETWEEN_REPORTS: Duration = Duration::from_secs(1);

/// An unchanged report is sent again after this long. The server ends the
/// login of a person who lost access when it receives a report, and leaves one
/// that could not be ended alone for ten minutes. Without another report it
/// would not ask again.
const REPEATED_AFTER: Duration = Duration::from_secs(11 * 60);

/// Make one per connection. Answers to an earlier connection's requests end
/// with it: its server has already answered for this machine.
pub(crate) struct Link {
    service: Service,
    /// The server said that it understands reports. Until then it is sent
    /// none, because it could not parse them.
    negotiated: bool,
    changes: watch::Receiver<u64>,
    /// What this server was told last.
    sent: Option<CodexMachineReport>,
    not_before: Instant,
    repeat_at: Instant,
    pub(super) between_reports: Duration,
    pub(super) repeated_after: Duration,
    /// An answer whose report goes first.
    answer: Option<DaemonToServer>,
    receipts: mpsc::UnboundedReceiver<DaemonToServer>,
    answer_to: mpsc::UnboundedSender<DaemonToServer>,
}

impl Link {
    pub fn new(service: Service) -> Self {
        let (answer_to, receipts) = mpsc::unbounded_channel();
        Self {
            changes: service.changes(),
            service,
            negotiated: false,
            sent: None,
            not_before: Instant::now(),
            repeat_at: Instant::now(),
            between_reports: BETWEEN_REPORTS,
            repeated_after: REPEATED_AFTER,
            answer: None,
            receipts,
            answer_to,
        }
    }

    /// The server answered a registration. It is told everything again.
    pub fn registered(&mut self, negotiated_capabilities: &[String]) {
        self.negotiated = negotiated_capabilities
            .iter()
            .any(|capability| capability == shared::CODEX_INSTANCES_CAPABILITY);
        self.sent = None;
    }

    /// Hand a request on. Its answer comes out of [`Link::next`].
    pub fn command(&self, command: CodexInstanceCommand) {
        if self.negotiated {
            self.service.submit(command, self.answer_to.clone());
        }
    }

    /// The machine's report, if the server is due one. After a registration it
    /// always is, also when there is no instance: until then the server knows
    /// nothing and refuses every change.
    pub fn report(&mut self) -> Option<DaemonToServer> {
        if !self.negotiated {
            return None;
        }
        // Before the report is made, so that no later change is taken for part
        // of it.
        self.changes.mark_unchanged();
        let report = self.service.report();
        let now = Instant::now();
        if self.sent.as_ref() == Some(&report) && now < self.repeat_at {
            return None;
        }
        self.sent = Some(report.clone());
        self.not_before = now + self.between_reports;
        self.repeat_at = now + self.repeated_after;
        Some(DaemonToServer::CodexInstances {
            report: Box::new(report),
        })
    }

    /// The next message for the server. Waits for ever when there is none.
    /// Dropping the future loses nothing.
    ///
    /// An accepted change is in a report before its answer goes out, at once
    /// and whenever the last report was. The server decides the next change by
    /// what it was reported: a person who adds a login and signs in to it
    /// straight away would be told that it does not exist.
    pub async fn next(&mut self) -> DaemonToServer {
        if !self.negotiated {
            return std::future::pending().await;
        }
        loop {
            if let Some(answer) = self.answer.take() {
                return answer;
            }
            let first = self.sent.is_none();
            tokio::select! {
                biased;
                Some(answer) = self.receipts.recv() => {
                    if !matches!(
                        answer,
                        DaemonToServer::CodexInstanceReceipt { accepted: true, .. }
                    ) {
                        return answer;
                    }
                    self.answer = Some(answer);
                }
                () = due(&mut self.changes, first, self.not_before) => {}
                () = tokio::time::sleep_until(self.repeat_at), if !first => {}
            }
            if let Some(report) = self.report() {
                return report;
            }
        }
    }
}

async fn due(changes: &mut watch::Receiver<u64>, first: bool, not_before: Instant) {
    if !first {
        if changes.changed().await.is_err() {
            return std::future::pending().await;
        }
        // Still unseen, should this future be dropped while it waits below.
        changes.mark_changed();
    }
    tokio::time::sleep_until(not_before).await;
}
