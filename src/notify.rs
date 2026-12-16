//! Notifications about the package's events, by mail and Slack.

use laravel::mail::{Address, Mailable, Message};
use laravel::notification::{self, Mail, Notification, ReceivesMail, ReceivesSlack, Slack, ToChannel, ToMail};
use laravel::slack::{self, Route};

use crate::config::BackupConfig;
use crate::events::{BackupFailed, BackupSucceeded, CleanupFailed, CleanupSucceeded, Unhealthy};

/// Tells the addresses in `BACKUP_NOTIFY_MAIL` and the webhook in `BACKUP_NOTIFY_SLACK_WEBHOOK`
/// about one of the package's events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupNotification {
    /// The email's subject and the Slack message's title.
    pub subject: String,
    /// The message's body, one line each.
    pub lines: Vec<String>,
}

/// Where the package's notifications go: an email address or a Slack webhook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    /// The email address, if this recipient gets email.
    pub mail: Option<String>,
    /// The Slack incoming webhook, if this recipient gets Slack messages.
    pub slack_webhook: Option<String>,
}

impl Recipient {
    /// The recipients that the package's settings name.
    #[must_use]
    pub fn from_config(config: &BackupConfig) -> Vec<Self> {
        let mut recipients: Vec<Self> = config
            .notify_mail
            .iter()
            .map(|address| Self {
                mail: Some(address.clone()),
                slack_webhook: None,
            })
            .collect();
        if let Some(webhook) = &config.notify_slack_webhook {
            recipients.push(Self {
                mail: None,
                slack_webhook: Some(webhook.clone()),
            });
        }

        recipients
    }
}

impl ReceivesMail for Recipient {
    fn mail_address(&self) -> Option<Address> {
        self.mail.as_deref().map(Address::new)
    }
}

impl ReceivesSlack for Recipient {
    fn slack_route(&self) -> Option<Route> {
        self.slack_webhook.as_deref().map(Route::webhook)
    }
}

impl Notification<Recipient> for BackupNotification {
    type Channels = (Mail, Slack);
}

impl ToMail<Recipient> for BackupNotification {
    fn mail(&self, _recipient: &Recipient) -> laravel::Result<impl Mailable> {
        Ok(Message::new().subject(self.subject.clone()).text(self.lines.join("\n")))
    }
}

impl ToChannel<Slack, Recipient> for BackupNotification {
    fn message(&self, _recipient: &Recipient) -> laravel::Result<impl Into<slack::Message>> {
        Ok(slack::Message::new(format!(
            "*{}*\n{}",
            self.subject,
            self.lines.join("\n")
        )))
    }
}

/// An event the package dispatches, with its notification.
pub(crate) trait BackupEvent: Clone + Send + Sync + 'static {
    /// The notification about the event, and whether the event is a failure.
    fn notification(&self) -> (BackupNotification, bool);
}

impl BackupEvent for BackupSucceeded {
    fn notification(&self) -> (BackupNotification, bool) {
        let lines = vec![
            format!(
                "A new backup of {} was stored on the {} disk at {}.",
                self.name, self.disk, self.path
            ),
            format!("Size: {} bytes. Took {} ms.", self.size, self.duration_ms),
        ];

        (make(format!("Successful new backup of {}", self.name), lines), false)
    }
}

impl BackupEvent for BackupFailed {
    fn notification(&self) -> (BackupNotification, bool) {
        let place = self
            .disk
            .as_ref()
            .map_or_else(|| "made".to_owned(), |disk| format!("stored on the {disk} disk"));
        let lines = vec![
            format!("The backup of {} couldn't be {place}.", self.name),
            format!("Error: {}", self.error),
        ];

        (make(format!("Failed backup of {}", self.name), lines), true)
    }
}

impl BackupEvent for CleanupSucceeded {
    fn notification(&self) -> (BackupNotification, bool) {
        let lines = vec![
            format!(
                "Deleted {} old backups of {} from the {} disk.",
                self.deleted.len(),
                self.name,
                self.disk
            ),
            format!("{} backups are left, using {} bytes.", self.kept, self.size),
        ];

        (
            make(format!("Clean up of {} backups successful", self.name), lines),
            false,
        )
    }
}

impl BackupEvent for CleanupFailed {
    fn notification(&self) -> (BackupNotification, bool) {
        let lines = vec![
            format!(
                "The old backups of {} on the {} disk couldn't be cleaned up.",
                self.name, self.disk
            ),
            format!("Error: {}", self.error),
        ];

        (
            make(format!("Cleaning up the backups of {} failed", self.name), lines),
            true,
        )
    }
}

impl BackupEvent for Unhealthy {
    fn notification(&self) -> (BackupNotification, bool) {
        let mut lines = vec![format!(
            "The backups of {} on the {} disk are unhealthy:",
            self.name, self.disk
        )];
        lines.extend(self.problems.iter().cloned());

        (
            make(format!("Important: the backups of {} are unhealthy", self.name), lines),
            true,
        )
    }
}

fn make(subject: String, lines: Vec<String>) -> BackupNotification {
    BackupNotification { subject, lines }
}

/// Dispatches the event, then notifies the recipients when it's a failure, or a success and
/// `BACKUP_NOTIFY_SUCCESS` is on. A listener or a notification that fails is reported, so it
/// can't hide the outcome of the backup itself.
pub(crate) async fn emit<E: BackupEvent>(config: &BackupConfig, event: E) {
    if let Err(error) = laravel::event::dispatch(event.clone()).await {
        laravel::report(error);
    }
    let recipients = Recipient::from_config(config);
    let (notification, failure) = event.notification();
    if recipients.is_empty() || !(failure || config.notify_success) {
        return;
    }
    if let Err(error) = notification::to(recipients.as_slice()).send(notification).await {
        laravel::report(error);
    }
}
