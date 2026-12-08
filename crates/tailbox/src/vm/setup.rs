//! Account setup flow as a pure state machine.
//!
//! Steps: **Email** → **Servers** (detected, editable) → **Sign in** (password, or "Sign in with
//! Google/Microsoft") → **Testing** → **Done**. The dialog sends [`Msg`]s; [`SetupModel::update`]
//! changes the model and may return a [`Command`] for the glue to run on the runtime through the
//! [`AccountSetupService`](crate::AccountSetupService); the result comes back as another [`Msg`].

use crate::backend::{Discovered, DiscoverySource, SetupError};
use tailbox_core::{Account, AccountId, AuthKind, OAuthProvider, Security, ServerCfg};

/// Where the user is in the flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Asking for the e-mail address (and looking up settings).
    Email,
    /// Showing the detected server settings for editing.
    Servers,
    /// Choosing how to sign in.
    SignIn,
    /// Testing the connection and saving the account.
    Testing,
    /// The account was added.
    Done,
}

/// User input and results of background work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// The e-mail field changed.
    EmailChanged(String),
    /// "Continue" on the first page: start discovery.
    SubmitEmail,
    /// Discovery finished.
    Discovered(Result<Discovered, SetupError>),
    /// Server form edits.
    ImapHost(String),
    /// IMAP port text.
    ImapPort(String),
    /// SMTP host.
    SmtpHost(String),
    /// SMTP port text.
    SmtpPort(String),
    /// "Next" on the servers page.
    ConfirmServers,
    /// The password field changed.
    PasswordChanged(String),
    /// Switch from `OAuth2` to a password.
    UsePassword,
    /// Sign in with the typed password.
    SignInPassword,
    /// Sign in through the provider's page in the browser.
    SignInOAuth,
    /// The connection test (password or `OAuth2`) finished.
    Tested(Result<(), SetupError>),
    /// Saving the account finished.
    Finished(Result<(), SetupError>),
    /// "Back".
    Back,
}

/// Background work the glue must start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Look up the settings for this address.
    Discover(String),
    /// Test a password login.
    TestPassword {
        /// The account being configured.
        account: Account,
        /// Password typed by the user.
        password: String,
    },
    /// Run the browser sign-in.
    OAuth {
        /// The account being configured.
        account: Account,
        /// Provider to sign in with.
        provider: OAuthProvider,
    },
    /// Persist the account (and password) and start syncing.
    Finish {
        /// The account.
        account: Account,
        /// The password, for password accounts.
        password: Option<String>,
    },
}

/// Everything the setup dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupModel {
    /// Current page.
    pub step: Step,
    /// E-mail address as typed.
    pub email: String,
    /// Account name (from discovery).
    pub display_name: String,
    /// IMAP host.
    pub imap_host: String,
    /// IMAP port as typed.
    pub imap_port: String,
    imap_security: Security,
    /// SMTP host.
    pub smtp_host: String,
    /// SMTP port as typed.
    pub smtp_port: String,
    smtp_security: Security,
    /// Sign-in method.
    pub auth: AuthKind,
    /// Password as typed.
    pub password: String,
    /// Where the detected settings came from.
    pub source: Option<DiscoverySource>,
    /// A background job runs (disable buttons, show a spinner).
    pub busy: bool,
    /// Message for the current page, if the last step failed.
    pub error: Option<String>,
    /// Status line while testing.
    pub status: String,
    /// The test succeeded and the account is being saved.
    saving: bool,
}

impl Default for SetupModel {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `email` looks like `local@domain.tld`.
///
/// ```
/// use tailbox::vm::setup::is_valid_email;
/// assert!(is_valid_email("ann@example.com"));
/// assert!(!is_valid_email("ann@example"));
/// ```
pub fn is_valid_email(email: &str) -> bool {
    let e = email.trim();
    let Some((local, domain)) = e.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !e.contains(char::is_whitespace)
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn slug(email: &str) -> String {
    email
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn security_for(port: u16, previous: Security) -> Security {
    match port {
        143 | 587 => Security::StartTls,
        993 | 465 => Security::Tls,
        _ => previous,
    }
}

impl SetupModel {
    /// A fresh dialog.
    pub fn new() -> Self {
        Self {
            step: Step::Email,
            email: String::new(),
            display_name: String::new(),
            imap_host: String::new(),
            imap_port: "993".into(),
            imap_security: Security::Tls,
            smtp_host: String::new(),
            smtp_port: "465".into(),
            smtp_security: Security::Tls,
            auth: AuthKind::Password,
            password: String::new(),
            source: None,
            busy: false,
            error: None,
            status: String::new(),
            saving: false,
        }
    }

    /// The primary button of the current page can be pressed.
    pub fn can_continue(&self) -> bool {
        if self.busy {
            return false;
        }
        match self.step {
            Step::Email => is_valid_email(&self.email),
            Step::Servers => self.servers_error().is_none(),
            Step::SignIn => match self.auth {
                AuthKind::Password => !self.password.is_empty(),
                AuthKind::OAuth2(_) => true,
            },
            Step::Testing => false,
            Step::Done => true,
        }
    }

    /// The page can go back.
    pub fn can_go_back(&self) -> bool {
        !self.busy && matches!(self.step, Step::Servers | Step::SignIn)
    }

    /// Label of the provider button ("Sign in with Google"), if the account uses `OAuth2`.
    pub fn oauth_label(&self) -> Option<&'static str> {
        match self.auth {
            AuthKind::OAuth2(OAuthProvider::Google) => Some("Sign in with Google"),
            AuthKind::OAuth2(OAuthProvider::Microsoft) => Some("Sign in with Microsoft"),
            AuthKind::Password => None,
        }
    }

    /// Hint under the server form describing where the values came from.
    pub fn source_hint(&self) -> &'static str {
        match self.source {
            Some(DiscoverySource::BuiltIn) => "Settings from Tailbox's provider list.",
            Some(DiscoverySource::Autoconfig) => "Settings found through autoconfiguration.",
            Some(DiscoverySource::Manual) => "No settings found. Please check them carefully.",
            None => "",
        }
    }

    fn servers_error(&self) -> Option<&'static str> {
        if self.imap_host.trim().is_empty() || self.smtp_host.trim().is_empty() {
            Some("Enter the server names.")
        } else if self.imap_port.trim().parse::<u16>().is_err()
            || self.smtp_port.trim().parse::<u16>().is_err()
        {
            Some("Ports must be numbers between 1 and 65535.")
        } else {
            None
        }
    }

    /// The account described by the form, or `None` while the form is invalid.
    pub fn account(&self) -> Option<Account> {
        let imap_port = self.imap_port.trim().parse().ok()?;
        let smtp_port = self.smtp_port.trim().parse().ok()?;
        let email = self.email.trim().to_owned();
        Some(Account {
            id: AccountId::new(slug(&email)),
            display_name: if self.display_name.is_empty() {
                email.clone()
            } else {
                self.display_name.clone()
            },
            email,
            imap: ServerCfg {
                host: self.imap_host.trim().into(),
                port: imap_port,
                security: self.imap_security,
            },
            smtp: ServerCfg {
                host: self.smtp_host.trim().into(),
                port: smtp_port,
                security: self.smtp_security,
            },
            auth: self.auth,
            special_folders: vec![],
        })
    }

    /// Apply a message; returns work for the glue to start.
    #[allow(clippy::too_many_lines)] // one flat match over all messages reads best
    pub fn update(&mut self, msg: Msg) -> Option<Command> {
        match msg {
            Msg::EmailChanged(e) => {
                self.email = e;
                self.error = None;
                None
            }
            Msg::SubmitEmail => {
                if self.step != Step::Email || !self.can_continue() {
                    return None;
                }
                self.busy = true;
                self.error = None;
                Some(Command::Discover(self.email.trim().to_owned()))
            }
            Msg::Discovered(result) => {
                self.busy = false;
                match result {
                    Ok(d) => {
                        self.display_name = d.display_name;
                        self.imap_host = d.imap.host;
                        self.imap_port = d.imap.port.to_string();
                        self.imap_security = d.imap.security;
                        self.smtp_host = d.smtp.host;
                        self.smtp_port = d.smtp.port.to_string();
                        self.smtp_security = d.smtp.security;
                        self.auth = d.auth;
                        self.source = Some(d.source);
                        self.step = Step::Servers;
                    }
                    Err(e) => self.error = Some(e.0),
                }
                None
            }
            Msg::ImapHost(h) => {
                self.imap_host = h;
                None
            }
            Msg::ImapPort(p) => {
                if let Ok(n) = p.trim().parse() {
                    self.imap_security = security_for(n, self.imap_security);
                }
                self.imap_port = p;
                None
            }
            Msg::SmtpHost(h) => {
                self.smtp_host = h;
                None
            }
            Msg::SmtpPort(p) => {
                if let Ok(n) = p.trim().parse() {
                    self.smtp_security = security_for(n, self.smtp_security);
                }
                self.smtp_port = p;
                None
            }
            Msg::ConfirmServers => {
                if self.step != Step::Servers {
                    return None;
                }
                self.error = self.servers_error().map(str::to_owned);
                if self.error.is_none() {
                    self.step = Step::SignIn;
                }
                None
            }
            Msg::PasswordChanged(p) => {
                self.password = p;
                self.error = None;
                None
            }
            Msg::UsePassword => {
                self.auth = AuthKind::Password;
                self.error = None;
                None
            }
            Msg::SignInPassword => {
                if self.step != Step::SignIn || self.auth != AuthKind::Password {
                    return None;
                }
                if self.password.is_empty() {
                    self.error = Some("Enter your password.".into());
                    return None;
                }
                let account = self.account()?;
                self.begin_test("Checking the password…");
                Some(Command::TestPassword {
                    account,
                    password: self.password.clone(),
                })
            }
            Msg::SignInOAuth => {
                let AuthKind::OAuth2(provider) = self.auth else {
                    return None;
                };
                if self.step != Step::SignIn {
                    return None;
                }
                let account = self.account()?;
                self.begin_test("Waiting for you to sign in in the browser…");
                Some(Command::OAuth { account, provider })
            }
            Msg::Tested(Ok(())) => {
                if self.step != Step::Testing || self.saving {
                    return None;
                }
                self.saving = true;
                self.status = "Saving the account…".into();
                let account = self.account()?;
                let password = (self.auth == AuthKind::Password).then(|| self.password.clone());
                Some(Command::Finish { account, password })
            }
            Msg::Tested(Err(e)) | Msg::Finished(Err(e)) => {
                self.busy = false;
                self.saving = false;
                self.step = Step::SignIn;
                self.error = Some(e.0);
                None
            }
            Msg::Finished(Ok(())) => {
                self.busy = false;
                self.saving = false;
                self.step = Step::Done;
                None
            }
            Msg::Back => {
                if !self.can_go_back() {
                    return None;
                }
                self.error = None;
                self.step = match self.step {
                    Step::SignIn => Step::Servers,
                    _ => Step::Email,
                };
                None
            }
        }
    }

    fn begin_test(&mut self, status: &str) {
        self.step = Step::Testing;
        self.busy = true;
        self.error = None;
        self.status = status.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(auth: AuthKind) -> Discovered {
        Discovered {
            display_name: "Gmail".into(),
            imap: ServerCfg {
                host: "imap.gmail.com".into(),
                port: 993,
                security: Security::Tls,
            },
            smtp: ServerCfg {
                host: "smtp.gmail.com".into(),
                port: 465,
                security: Security::Tls,
            },
            auth,
            source: DiscoverySource::BuiltIn,
        }
    }

    fn at_servers(auth: AuthKind) -> SetupModel {
        let mut m = SetupModel::new();
        m.update(Msg::EmailChanged("Ann@Gmail.com".into()));
        assert!(m.update(Msg::SubmitEmail).is_some());
        m.update(Msg::Discovered(Ok(found(auth))));
        m
    }

    fn at_sign_in(auth: AuthKind) -> SetupModel {
        let mut m = at_servers(auth);
        m.update(Msg::ConfirmServers);
        assert_eq!(m.step, Step::SignIn);
        m
    }

    #[test]
    fn email_validation() {
        for ok in ["a@b.co", " ann@example.com "] {
            assert!(is_valid_email(ok), "{ok}");
        }
        for bad in [
            "",
            "a",
            "a@b",
            "@b.com",
            "a b@c.com",
            "a@@b.com",
            "a@.com",
            "a@b.",
        ] {
            assert!(!is_valid_email(bad), "{bad}");
        }
    }

    #[test]
    fn continue_button_follows_the_email_field() {
        let mut m = SetupModel::default();
        assert!(!m.can_continue() && !m.can_go_back());
        assert_eq!(m.update(Msg::SubmitEmail), None);
        m.update(Msg::EmailChanged("ann@example.com".into()));
        assert!(m.can_continue());
    }

    #[test]
    fn discovery_fills_the_form() {
        let mut m = SetupModel::new();
        m.update(Msg::EmailChanged("ann@gmail.com".into()));
        let cmd = m.update(Msg::SubmitEmail);
        assert_eq!(cmd, Some(Command::Discover("ann@gmail.com".into())));
        assert!(m.busy && !m.can_continue());
        m.update(Msg::Discovered(Ok(found(AuthKind::OAuth2(
            OAuthProvider::Google,
        )))));
        assert_eq!(m.step, Step::Servers);
        assert!(!m.busy);
        assert_eq!(
            (m.imap_host.as_str(), m.imap_port.as_str()),
            ("imap.gmail.com", "993")
        );
        assert_eq!(m.smtp_port, "465");
        assert_eq!(m.source_hint(), "Settings from Tailbox's provider list.");
        assert_eq!(m.oauth_label(), Some("Sign in with Google"));
        assert!(m.can_go_back());
    }

    #[test]
    fn discovery_failure_stays_on_the_first_page() {
        let mut m = SetupModel::new();
        m.update(Msg::EmailChanged("ann@example.com".into()));
        m.update(Msg::SubmitEmail);
        m.update(Msg::Discovered(Err(SetupError("offline".into()))));
        assert_eq!(m.step, Step::Email);
        assert_eq!(m.error.as_deref(), Some("offline"));
        m.update(Msg::EmailChanged("ann@example.org".into()));
        assert!(m.error.is_none());
    }

    #[test]
    fn server_form_validation_and_security_by_port() {
        let mut m = at_servers(AuthKind::Password);
        m.update(Msg::ImapHost(" ".into()));
        assert!(!m.can_continue());
        m.update(Msg::ConfirmServers);
        assert_eq!(m.step, Step::Servers);
        assert_eq!(m.error.as_deref(), Some("Enter the server names."));
        m.update(Msg::ImapHost("imap.example.org".into()));
        m.update(Msg::ImapPort("x".into()));
        m.update(Msg::ConfirmServers);
        assert_eq!(
            m.error.as_deref(),
            Some("Ports must be numbers between 1 and 65535.")
        );
        m.update(Msg::ImapPort("143".into()));
        m.update(Msg::SmtpHost("smtp.example.org".into()));
        m.update(Msg::SmtpPort("587".into()));
        let acc = m.account().unwrap();
        assert_eq!(acc.imap.security, Security::StartTls);
        assert_eq!(acc.smtp.security, Security::StartTls);
        m.update(Msg::ImapPort("993".into()));
        m.update(Msg::SmtpPort("465".into()));
        m.update(Msg::SmtpPort("2525".into())); // unknown port keeps the previous security
        let acc = m.account().unwrap();
        assert_eq!(acc.imap.security, Security::Tls);
        assert_eq!(acc.smtp.security, Security::Tls);
        m.update(Msg::ConfirmServers);
        assert_eq!(m.step, Step::SignIn);
        // ConfirmServers is ignored elsewhere
        m.update(Msg::ConfirmServers);
        assert_eq!(m.step, Step::SignIn);
    }

    #[test]
    fn account_is_built_from_the_form() {
        let m = at_servers(AuthKind::Password);
        let a = m.account().unwrap();
        assert_eq!(a.id.as_str(), "ann-gmail-com");
        assert_eq!(a.email, "Ann@Gmail.com");
        assert_eq!(a.display_name, "Gmail");
        let mut bad = m.clone();
        bad.imap_port = "nope".into();
        assert!(bad.account().is_none());
        let mut unnamed = m;
        unnamed.display_name.clear();
        assert_eq!(unnamed.account().unwrap().display_name, "Ann@Gmail.com");
    }

    #[test]
    fn password_flow_succeeds() {
        let mut m = at_sign_in(AuthKind::Password);
        assert!(!m.can_continue());
        assert_eq!(m.update(Msg::SignInPassword), None);
        assert_eq!(m.error.as_deref(), Some("Enter your password."));
        m.update(Msg::PasswordChanged("hunter2".into()));
        assert!(m.error.is_none() && m.can_continue());
        let Some(Command::TestPassword { password, .. }) = m.update(Msg::SignInPassword) else {
            panic!("expected TestPassword");
        };
        assert_eq!(password, "hunter2");
        assert_eq!(m.step, Step::Testing);
        assert!(m.busy && !m.can_go_back() && !m.can_continue());
        let Some(Command::Finish { password, account }) = m.update(Msg::Tested(Ok(()))) else {
            panic!("expected Finish");
        };
        assert_eq!(password.as_deref(), Some("hunter2"));
        assert_eq!(account.id.as_str(), "ann-gmail-com");
        assert_eq!(m.status, "Saving the account…");
        // a duplicate success report is ignored
        assert_eq!(m.update(Msg::Tested(Ok(()))), None);
        m.update(Msg::Finished(Ok(())));
        assert_eq!(m.step, Step::Done);
        assert!(m.can_continue() && !m.busy);
    }

    #[test]
    fn wrong_password_returns_to_sign_in_with_the_error() {
        let mut m = at_sign_in(AuthKind::Password);
        m.update(Msg::PasswordChanged("wrong".into()));
        m.update(Msg::SignInPassword);
        m.update(Msg::Tested(Err(SetupError("rejected".into()))));
        assert_eq!(m.step, Step::SignIn);
        assert_eq!(m.error.as_deref(), Some("rejected"));
        assert!(!m.busy);
        // and saving can fail too
        m.update(Msg::SignInPassword);
        m.update(Msg::Tested(Ok(())));
        m.update(Msg::Finished(Err(SetupError("duplicate".into()))));
        assert_eq!(m.error.as_deref(), Some("duplicate"));
        // after a failed save a new test may finish again
        m.update(Msg::SignInPassword);
        assert!(m.update(Msg::Tested(Ok(()))).is_some());
    }

    #[test]
    fn oauth_flow_and_switch_to_password() {
        let mut m = at_sign_in(AuthKind::OAuth2(OAuthProvider::Microsoft));
        assert_eq!(m.oauth_label(), Some("Sign in with Microsoft"));
        assert!(m.can_continue());
        assert_eq!(m.update(Msg::SignInPassword), None);
        let Some(Command::OAuth { provider, .. }) = m.update(Msg::SignInOAuth) else {
            panic!("expected OAuth");
        };
        assert_eq!(provider, OAuthProvider::Microsoft);
        let Some(Command::Finish { password, .. }) = m.update(Msg::Tested(Ok(()))) else {
            panic!("expected Finish");
        };
        assert_eq!(password, None);

        let mut m = at_sign_in(AuthKind::OAuth2(OAuthProvider::Google));
        m.update(Msg::UsePassword);
        assert_eq!(m.auth, AuthKind::Password);
        assert_eq!(m.oauth_label(), None);
        assert_eq!(m.update(Msg::SignInOAuth), None);
    }

    #[test]
    fn oauth_ignored_outside_sign_in() {
        let mut m = at_servers(AuthKind::OAuth2(OAuthProvider::Google));
        assert_eq!(m.update(Msg::SignInOAuth), None);
        assert_eq!(m.update(Msg::SignInPassword), None);
    }

    #[test]
    fn back_navigation() {
        let mut m = at_sign_in(AuthKind::Password);
        m.update(Msg::Back);
        assert_eq!(m.step, Step::Servers);
        m.update(Msg::Back);
        assert_eq!(m.step, Step::Email);
        assert_eq!(m.update(Msg::Back), None);
        assert_eq!(m.step, Step::Email);
        // not while testing
        let mut m = at_sign_in(AuthKind::Password);
        m.update(Msg::PasswordChanged("x".into()));
        m.update(Msg::SignInPassword);
        m.update(Msg::Back);
        assert_eq!(m.step, Step::Testing);
    }

    #[test]
    fn stale_messages_are_ignored() {
        let mut m = SetupModel::new();
        assert_eq!(m.update(Msg::Tested(Ok(()))), None);
        assert_eq!(m.step, Step::Email);
        assert_eq!(m.update(Msg::ConfirmServers), None);
        assert_eq!(m.update(Msg::SignInOAuth), None);
    }

    #[test]
    fn source_hints() {
        let mut m = SetupModel::new();
        assert_eq!(m.source_hint(), "");
        m.source = Some(DiscoverySource::Autoconfig);
        assert!(m.source_hint().contains("autoconfiguration"));
        m.source = Some(DiscoverySource::Manual);
        assert!(m.source_hint().contains("No settings"));
    }
}
