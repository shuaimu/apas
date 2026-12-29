//! One connection to the server: the reports and answers that go over it.

use std::time::Duration;

use shared::{CodexInstanceCommand, CodexMachineReport, DaemonToServer};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::Service;

/// A sign-in or a closing project changes the report several times in a
/// moment.
const BETWEEN_REPORTS: Duration = Duration::from_secs(1);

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

    /// The next message for the server. Waits for ever when there is none.
    /// Dropping the future loses nothing.
    pub async fn next(&mut self) -> DaemonToServer {
        if !self.negotiated {
            return std::future::pending().await;
        }
        loop {
            tokio::select! {
                biased;
                Some(receipt) = self.receipts.recv() => return receipt,
                () = due(&mut self.changes, self.sent.is_none(), self.not_before) => {
                    // Before the report is made, so that no later change is
                    // taken for part of it.
                    self.changes.mark_unchanged();
                    let report = self.service.report();
                    if self.sent.as_ref() != Some(&report) {
                        self.sent = Some(report.clone());
                        self.not_before = Instant::now() + BETWEEN_REPORTS;
                        return DaemonToServer::CodexInstances {
                            report: Box::new(report),
                        };
                    }
                }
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
