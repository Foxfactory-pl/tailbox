//! [`DemoBackend`]: an in-memory backend with realistic fake mail.
//!
//! Selected with `--demo` or `TAILBOX_DEMO=1`. It answers every [`Effect`] synchronously from
//! memory, so the UI is fully usable (reading, delete/archive with undo, account setup) before
//! the real sync engine and auth layer are wired in. Dates are relative to the injected
//! [`Clock`], so "today" always looks like today.

use crate::backend::{
    AccountSetupService, Backend, BackendEvent, Discovered, DiscoverySource, FolderInfo, SetupError,
};
use async_channel::{Receiver, Sender};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tailbox_core::{
    Account, AccountId, Action, Address, AttachmentMeta, AuthKind, Clock, Effect, Flags, Mailbox,
    MailboxRole, MessageId, MessageSummary, OAuthProvider, OpKind, ParsedMessage, Security,
    ServerCfg, Timestamp, View,
};

/// One canned message.
struct Tmpl {
    from: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    /// Minutes before "now".
    age_min: i64,
    unread: bool,
    attachment: Option<(&'static str, usize)>,
}

const fn t(
    from: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    age_min: i64,
    unread: bool,
    attachment: Option<(&'static str, usize)>,
) -> Tmpl {
    Tmpl {
        from,
        subject,
        body,
        age_min,
        unread,
        attachment,
    }
}

const PERSONAL: &[Tmpl] = &[
    t(
        ("Maya Okafor", "maya@lakeside.example"),
        "Saturday hike?",
        "Hey!\n\nThe forecast looks great for Saturday. Want to do the ridge loop? We could leave around 8 and be back for lunch.\n\nMaya\n\n-- \nSent from my phone",
        14,
        true,
        None,
    ),
    t(
        ("Kuba Nowak", "kuba@nowak.example"),
        "Photos from the weekend",
        "Here are the best ones from the lake. I picked twelve; the rest are in the shared album.\n\nOn Sunday, Ada wrote:\n> Can you send the photos when you have a minute?\n> No rush!\n\nCheers,\nKuba",
        95,
        true,
        Some(("lake-weekend.zip", 18_400_000)),
    ),
    t(
        ("Penny's Bakery", "orders@pennys.example"),
        "Your order is on its way",
        "Your order #48213 has shipped and should arrive tomorrow between 9 and 12.\n\n2 × sourdough loaf\n1 × cardamom buns (6)\n\nThank you for supporting a small bakery!",
        260,
        false,
        None,
    ),
    t(
        ("Dr. Elena Wójcik", "elena@clinic.example"),
        "Appointment confirmation",
        "This confirms your appointment on Thursday at 10:30.\n\nPlease arrive ten minutes early and bring your insurance card.\n\nKind regards,\nDr. Wójcik's office",
        24 * 60 + 40,
        false,
        None,
    ),
    t(
        ("Sam Rivera", "sam@rivera.example"),
        "Re: Moving boxes",
        "I can drop the boxes off tonight. Is the side door still open?\n\nOn Tuesday, you wrote:\n> Do you still have those moving boxes?\n> I need about ten.\n\n-- \nSam",
        2 * 24 * 60,
        false,
        None,
    ),
    t(
        ("City Library", "noreply@library.example"),
        "Your books are due soon",
        "The following items are due in 3 days:\n\n• The Overstory\n• A Pattern Language\n\nRenew online or at the desk.",
        3 * 24 * 60,
        true,
        None,
    ),
    t(
        ("Lena Fischer", "lena@fischer.example"),
        "Recipe you asked for",
        "Here is the lemon cake recipe, as promised. The trick is to use the zest of two lemons and let it rest overnight.\n\nLena",
        4 * 24 * 60,
        false,
        Some(("lemon-cake.pdf", 240_000)),
    ),
    t(
        ("Tomek", "tomek@lakeside.example"),
        "Concert tickets",
        "I got four tickets for the 14th. Let me know who is in and I'll send the details.",
        9 * 24 * 60,
        false,
        None,
    ),
    t(
        ("Streamly", "hello@streamly.example"),
        "Your January receipt",
        "Thanks for your payment of 12.99 EUR.\n\nThis receipt is for your records.",
        31 * 24 * 60,
        false,
        Some(("receipt-jan.pdf", 52_000)),
    ),
];

const WORK: &[Tmpl] = &[
    t(
        ("Priya Raman", "priya@northwind.example"),
        "Q3 roadmap: please review",
        "Hi,\n\nI've put the draft roadmap in the shared folder. The main open question is whether we can ship the new importer before the autumn release.\n\nCould you add your comments by Friday?\n\nThanks,\nPriya\n\n-- \nPriya Raman\nProduct, Northwind",
        6,
        true,
        Some(("roadmap-q3.pdf", 1_240_000)),
    ),
    t(
        ("Dmitri Volkov", "dmitri@northwind.example"),
        "Re: Build failing on main",
        "Found it: a stale cache key. I've pushed a fix and re-run the pipeline; it should be green in about ten minutes.\n\nOn Monday, Marta wrote:\n> The nightly build has been red since Friday.\n> Anyone looked at it?\n\nDmitri",
        38,
        true,
        None,
    ),
    t(
        ("Northwind HR", "hr@northwind.example"),
        "Reminder: submit your timesheet",
        "This is a friendly reminder to submit your timesheet by end of day Friday.\n\nThe HR team",
        140,
        false,
        None,
    ),
    t(
        ("Marta Zielińska", "marta@northwind.example"),
        "Design review notes",
        "Thanks everyone for joining. Summary:\n\n1. We keep the three-pane layout.\n2. Sidebar badges use the account color.\n3. Dark mode needs another contrast pass.\n\nNext review in two weeks.",
        5 * 60,
        false,
        None,
    ),
    t(
        ("Alex's Calendar", "calendar@northwind.example"),
        "Invitation: 1:1 with Priya",
        "Priya Raman invited you to a meeting.\n\nWhen: Wednesday 14:00 – 14:30\nWhere: Meeting room 3",
        26 * 60,
        false,
        None,
    ),
    t(
        ("Customer Success", "support@northwind.example"),
        "Escalation: Acme Corp",
        "Acme reports that exports time out for mailboxes over 50k messages. Can engineering take a look this week?\n\nI've attached the logs they sent.",
        2 * 24 * 60 + 200,
        true,
        Some(("acme-logs.txt", 380_000)),
    ),
    t(
        ("Jonas Weber", "jonas@partner.example"),
        "Contract draft v2",
        "Please find the updated draft attached. Changes are marked in the text; the payment terms in section 4 are new.\n\nBest,\nJonas",
        6 * 24 * 60,
        false,
        Some(("contract-v2.docx", 96_000)),
    ),
    t(
        ("Northwind IT", "it@northwind.example"),
        "Scheduled maintenance on Sunday",
        "The VPN will be unavailable on Sunday between 02:00 and 04:00 for maintenance.\n\nNo action is needed.",
        8 * 24 * 60,
        false,
        None,
    ),
];

const FOX: &[Tmpl] = &[
    t(
        ("cyberFolks", "info@cyberfolks.example"),
        "Faktura za domenę",
        "Dzień dobry,\n\nw załączniku przesyłamy fakturę za przedłużenie domeny na kolejny rok.\n\nZespół cyberFolks",
        55,
        true,
        Some(("faktura.pdf", 71_000)),
    ),
    t(
        ("Zofia Kowalska", "zofia@klient.example"),
        "Zapytanie o ofertę",
        "Dzień dobry,\n\nchcielibyśmy zamówić stronę dla naszej pracowni. Czy mogłaby Pani/Pan przesłać wycenę?\n\nPozdrawiam,\nZofia Kowalska",
        190,
        true,
        None,
    ),
    t(
        ("Piotr Mazur", "piotr@fox.example"),
        "Spotkanie w czwartek",
        "Czy czwartek o 15:00 Ci pasuje? Mogę zarezerwować salę.\n\nOn środa, Anna wrote:\n> Kiedy możemy się spotkać?\n\nPiotr",
        22 * 60,
        false,
        None,
    ),
    t(
        ("Uptime Monitor", "alerts@uptime.example"),
        "Resolved: fox.example was down for 4 min",
        "The incident has been resolved. Total downtime: 4 minutes.\n\nAffected check: HTTPS fox.example",
        3 * 24 * 60,
        false,
        None,
    ),
    t(
        ("Anna Lis", "anna@fox.example"),
        "Grafiki do strony",
        "Wrzuciłam grafiki do wspólnego folderu. Daj znać, jeśli czegoś brakuje.",
        5 * 24 * 60,
        false,
        Some(("grafiki.zip", 5_600_000)),
    ),
    t(
        ("Stripe", "receipts@stripe.example"),
        "Your payout is on the way",
        "A payout of 1,240.00 PLN is on its way to your bank account and should arrive in 2 business days.",
        12 * 24 * 60,
        false,
        None,
    ),
];

struct AccountSeed {
    id: &'static str,
    name: &'static str,
    email: &'static str,
    auth: AuthKind,
    imap: &'static str,
    extra_folders: &'static [&'static str],
    inbox: &'static [Tmpl],
}

const SEEDS: &[AccountSeed] = &[
    AccountSeed {
        id: "personal",
        name: "Personal",
        email: "alex.morgan@gmail.example",
        auth: AuthKind::OAuth2(OAuthProvider::Google),
        imap: "imap.gmail.example",
        extra_folders: &["Receipts"],
        inbox: PERSONAL,
    },
    AccountSeed {
        id: "work",
        name: "Work",
        email: "alex@northwind.example",
        auth: AuthKind::OAuth2(OAuthProvider::Microsoft),
        imap: "outlook.office365.example",
        extra_folders: &["Projects", "Projects/Atlas", "Projects/Beacon"],
        inbox: WORK,
    },
    AccountSeed {
        id: "fox",
        name: "Foxfactory",
        email: "alex@fox.example",
        auth: AuthKind::Password,
        imap: "mail.fox.example",
        extra_folders: &[],
        inbox: FOX,
    },
];

fn server(host: &str, port: u16, security: Security) -> ServerCfg {
    ServerCfg {
        host: host.into(),
        port,
        security,
    }
}

fn make_account(seed: &AccountSeed) -> Account {
    Account {
        id: AccountId::new(seed.id),
        display_name: seed.name.into(),
        email: seed.email.into(),
        imap: server(seed.imap, 993, Security::Tls),
        smtp: server(seed.imap, 465, Security::Tls),
        auth: seed.auth,
        special_folders: vec![],
    }
}

fn preview_of(body: &str) -> String {
    let flat = tailbox_mime::collapse_whitespace(body);
    flat.chars().take(tailbox_core::PREVIEW_MAX_CHARS).collect()
}

fn parsed_of(tmpl: &Tmpl, to: &str, date: Timestamp, subject: &str) -> ParsedMessage {
    ParsedMessage {
        message_id: Some(format!("{}@demo.example", date.as_millis())),
        from: Some(Address::named(tmpl.from.0, tmpl.from.1)),
        to: vec![Address::new(to)],
        subject: subject.into(),
        date: Some(date),
        text: tmpl.body.into(),
        attachments: tmpl
            .attachment
            .iter()
            .map(|(name, size)| AttachmentMeta {
                filename: (*name).into(),
                content_type: "application/octet-stream".into(),
                size: *size,
                content_id: None,
                inline: false,
            })
            .collect(),
        ..ParsedMessage::default()
    }
}

#[derive(Default)]
struct Data {
    accounts: Vec<Account>,
    /// Rows by (account, mailbox path).
    rows: BTreeMap<(AccountId, String), Vec<MessageSummary>>,
    bodies: BTreeMap<MessageId, ParsedMessage>,
    folders: BTreeMap<AccountId, Vec<Mailbox>>,
}

/// True when `text` contains the term (case-insensitive substring; the real index matches
/// word prefixes, which is close enough for demo data).
fn has_term(text: &str, term: &tailbox_core::Term) -> bool {
    let (tailbox_core::Term::Word(t) | tailbox_core::Term::Phrase(t)) = term;
    text.to_lowercase().contains(&t.to_lowercase())
}

impl Data {
    /// Messages matching `q`, newest first; Trash and Junk stay out like in the real index.
    fn search(&self, q: &tailbox_core::SearchQuery) -> Vec<MessageSummary> {
        let mut hits: Vec<MessageSummary> = self
            .rows
            .iter()
            .filter(|((_, path), _)| path != "Trash" && path != "Junk")
            .flat_map(|(_, rows)| rows)
            .filter(|m| {
                let people = |list: &[tailbox_core::Address]| {
                    list.iter()
                        .map(|a| format!("{} {}", a.name.as_deref().unwrap_or_default(), a.email))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let from = m.from.as_ref().map_or_else(String::new, |a| {
                    format!("{} {}", a.name.as_deref().unwrap_or_default(), a.email)
                });
                let to = people(&m.to);
                let body = self.bodies.get(&m.id).map_or("", |b| b.text.as_str());
                let all = format!("{from} {to} {} {body} {}", m.subject, m.preview);
                q.terms.iter().all(|t| has_term(&all, t))
                    && q.from.iter().all(|t| has_term(&from, t))
                    && q.to.iter().all(|t| has_term(&to, t))
                    && q.subject.iter().all(|t| has_term(&m.subject, t))
                    && (!q.has_attachment || m.has_attachments)
                    && q.after.is_none_or(|a| m.date >= a)
                    && q.before.is_none_or(|b| m.date < b)
            })
            .cloned()
            .collect();
        hits.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.id.cmp(&b.id)));
        hits
    }

    fn add_account(&mut self, account: Account, inbox: &[Tmpl], extra: &[&str], now: Timestamp) {
        let id = account.id.clone();
        let mut folders = vec![
            Mailbox::new(id.clone(), "INBOX", MailboxRole::Inbox),
            Mailbox::new(id.clone(), "Sent", MailboxRole::Sent),
            Mailbox::new(id.clone(), "Drafts", MailboxRole::Drafts),
            Mailbox::new(id.clone(), "Archive", MailboxRole::Archive),
            Mailbox::new(id.clone(), "Junk", MailboxRole::Junk),
            Mailbox::new(id.clone(), "Trash", MailboxRole::Trash),
        ];
        folders.extend(
            extra
                .iter()
                .map(|p| Mailbox::new(id.clone(), *p, MailboxRole::Other)),
        );
        for f in &mut folders {
            f.uidvalidity = 1;
        }
        for (i, tm) in inbox.iter().enumerate() {
            let uid = u32::try_from(i).unwrap_or(0) + 1;
            let date = now.plus_millis(-tm.age_min * 60_000);
            let mid = MessageId::new(id.clone(), "INBOX", 1, uid);
            let flags = if tm.unread { Flags::EMPTY } else { Flags::SEEN };
            let row = MessageSummary {
                id: mid.clone(),
                from: Some(Address::named(tm.from.0, tm.from.1)),
                to: vec![Address::new(account.email.clone())],
                subject: tm.subject.into(),
                date,
                flags,
                preview: preview_of(tm.body),
                has_attachments: tm.attachment.is_some(),
                size: u32::try_from(tm.body.len() + tm.attachment.map_or(0, |a| a.1)).unwrap_or(0),
                thread_key: String::new(),
            };
            self.bodies
                .insert(mid, parsed_of(tm, &account.email, date, tm.subject));
            self.rows
                .entry((id.clone(), "INBOX".into()))
                .or_default()
                .push(row);
        }
        self.folders.insert(id, folders);
        self.accounts.push(account);
    }

    fn infos(&self, account: &AccountId) -> Vec<FolderInfo> {
        self.folders
            .get(account)
            .into_iter()
            .flatten()
            .map(|m| {
                let rows = self.rows.get(&(account.clone(), m.path.clone()));
                FolderInfo {
                    mailbox: m.clone(),
                    unread: rows.map_or(0, |r| {
                        u32::try_from(r.iter().filter(|x| !x.flags.contains(Flags::SEEN)).count())
                            .unwrap_or(0)
                    }),
                    total: rows.map_or(0, |r| u32::try_from(r.len()).unwrap_or(0)),
                }
            })
            .collect()
    }

    /// Move rows between mailboxes (delete → Trash, archive → Archive ...).
    fn apply_op(&mut self, kind: &OpKind, targets: &[MessageId]) {
        let dest = match kind {
            OpKind::Delete => Some("Trash"),
            OpKind::Archive => Some("Archive"),
            OpKind::Spam => Some("Junk"),
            OpKind::NotSpam => Some("INBOX"),
            OpKind::MarkRead(_) | OpKind::Star(_) => None,
        };
        for id in targets {
            let key = (id.account.clone(), id.mailbox.clone());
            let Some(rows) = self.rows.get_mut(&key) else {
                continue;
            };
            let Some(pos) = rows.iter().position(|r| &r.id == id) else {
                continue;
            };
            match (kind, dest) {
                (_, Some(to)) => {
                    let mut row = rows.remove(pos);
                    row.id.mailbox = to.into();
                    let body = self.bodies.get(id).cloned();
                    if let Some(b) = body {
                        self.bodies.insert(row.id.clone(), b);
                    }
                    self.rows
                        .entry((id.account.clone(), to.into()))
                        .or_default()
                        .push(row);
                }
                (OpKind::MarkRead(read), None) => {
                    rows[pos].flags = rows[pos].flags.apply(
                        if *read { Flags::SEEN } else { Flags::EMPTY },
                        if *read { Flags::EMPTY } else { Flags::SEEN },
                    );
                }
                (OpKind::Star(on), None) => {
                    rows[pos].flags = rows[pos].flags.apply(
                        if *on { Flags::FLAGGED } else { Flags::EMPTY },
                        if *on { Flags::EMPTY } else { Flags::FLAGGED },
                    );
                }
                _ => {}
            }
        }
    }
}

struct Inner {
    data: Mutex<Data>,
    tx: Sender<BackendEvent>,
    clock: Arc<dyn Clock>,
    /// Ops waiting for `ExecuteOp`.
    ops: Mutex<BTreeMap<u64, (OpKind, Vec<MessageId>)>>,
}

impl Inner {
    fn data(&self) -> MutexGuard<'_, Data> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn emit(&self, e: impl Into<BackendEvent>) {
        let _ = self.tx.try_send(e.into());
    }
    fn emit_folders(&self, account: &AccountId) {
        let folders = self.data().infos(account);
        self.emit(BackendEvent::Folders {
            account: account.clone(),
            folders,
        });
    }
    fn announce_accounts(&self) {
        let accounts = self.data().accounts.clone();
        self.emit(Action::AccountsLoaded(accounts.clone()));
        for a in accounts {
            self.emit_folders(&a.id);
        }
    }
    fn sync_account(&self, account: &AccountId) {
        let batches: Vec<_> = {
            let d = self.data();
            d.folders
                .get(account)
                .into_iter()
                .flatten()
                .map(|m| {
                    let rows = d
                        .rows
                        .get(&(account.clone(), m.path.clone()))
                        .cloned()
                        .unwrap_or_default();
                    (m.path.clone(), rows)
                })
                .collect()
        };
        for (mailbox, messages) in batches {
            self.emit(Action::HeadersSynced {
                account: account.clone(),
                mailbox,
                messages,
                removed: vec![],
                end_reached: true,
                new_mail: false,
            });
        }
        self.emit_folders(account);
    }

    /// Everything of `view` in one page (the demo keeps it all in memory), newest first.
    fn page(&self, view: &View) -> Vec<MessageSummary> {
        let d = self.data();
        let mut rows: Vec<MessageSummary> = match view {
            View::Mailbox { account, path } => d
                .rows
                .get(&(account.clone(), path.clone()))
                .cloned()
                .unwrap_or_default(),
            View::Unified => d
                .rows
                .iter()
                .filter(|((_, path), _)| path == "INBOX")
                .flat_map(|(_, rows)| rows.iter().cloned())
                .collect(),
        };
        rows.sort_by_key(|m| std::cmp::Reverse(m.date));
        rows
    }
}

/// In-memory [`Backend`] with three fake accounts.
#[derive(Clone)]
pub struct DemoBackend {
    inner: Arc<Inner>,
    rx: Receiver<BackendEvent>,
}

impl std::fmt::Debug for DemoBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DemoBackend").finish_non_exhaustive()
    }
}

impl DemoBackend {
    /// A backend seeded with `accounts` demo accounts (0 to 3), dates relative to `clock`.
    pub fn new(clock: Arc<dyn Clock>, accounts: usize) -> Self {
        let (tx, rx) = async_channel::unbounded();
        let now = clock.now();
        let mut data = Data::default();
        for seed in SEEDS.iter().take(accounts) {
            data.add_account(make_account(seed), seed.inbox, seed.extra_folders, now);
        }
        let inner = Arc::new(Inner {
            data: Mutex::new(data),
            tx,
            clock,
            ops: Mutex::default(),
        });
        inner.announce_accounts();
        Self { inner, rx }
    }
}

impl Backend for DemoBackend {
    fn send(&self, effect: Effect) {
        let i = &self.inner;
        match effect {
            Effect::Sync(account) => i.sync_account(&account),
            Effect::LoadMore { view, before } => {
                // The first page is everything; later pages are empty.
                let messages = if before.is_none() {
                    i.page(&view)
                } else {
                    Vec::new()
                };
                i.emit(Action::PageLoaded {
                    view,
                    messages,
                    end_reached: true,
                });
            }
            Effect::FetchBody(id) => {
                let body = i.data().bodies.get(&id).cloned();
                i.emit(match body {
                    Some(b) => Action::BodyFetched(id, Box::new(b)),
                    None => Action::BodyFailed(id, "Message not found".into()),
                });
            }
            Effect::EnqueueOp(op) => {
                i.ops
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(op.id.0, (op.kind, op.targets));
            }
            Effect::CancelOp(id) => {
                i.ops
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id.0);
            }
            Effect::ExecuteOp(id) => {
                let op = i
                    .ops
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id.0);
                if let Some((kind, targets)) = op {
                    i.data().apply_op(&kind, &targets);
                    let accounts: std::collections::BTreeSet<_> =
                        targets.iter().map(|t| t.account.clone()).collect();
                    for a in accounts {
                        i.emit_folders(&a);
                    }
                }
                i.emit(Action::OpSucceeded(id));
            }
            Effect::Send { id, .. } => i.emit(Action::SendFinished(id)),
            Effect::RunSearch { query, text } => {
                let hits = i.data().search(&query);
                i.emit(Action::SearchResults {
                    text: text.clone(),
                    ids: hits.iter().map(|m| m.id.clone()).collect(),
                });
                i.emit(Action::SearchSummaries {
                    text,
                    messages: hits,
                });
            }
            Effect::Notify(_)
            | Effect::NewMail(_)
            | Effect::PersistSettings(_)
            | Effect::ShowError(_)
            | Effect::SaveDraft { .. } => {}
        }
    }

    fn events(&self) -> Receiver<BackendEvent> {
        self.rx.clone()
    }

    fn setup(&self) -> Arc<dyn AccountSetupService> {
        Arc::new(DemoSetup {
            inner: self.inner.clone(),
        })
    }
}

/// Setup service of the demo: discovers by domain, accepts any password except `wrong`.
struct DemoSetup {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DemoSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DemoSetup").finish_non_exhaustive()
    }
}

/// The password the demo rejects, so the failure path can be seen.
pub const DEMO_WRONG_PASSWORD: &str = "wrong";

#[async_trait]
impl AccountSetupService for DemoSetup {
    async fn discover(&self, email: &str) -> Result<Discovered, SetupError> {
        let domain = email
            .rsplit_once('@')
            .map(|(_, d)| d.trim().to_ascii_lowercase())
            .filter(|d| d.contains('.'))
            .ok_or_else(|| SetupError("Enter a complete e-mail address".into()))?;
        let found = |name: &str, host: &str, auth| Discovered {
            display_name: name.into(),
            imap: server(&format!("imap.{host}"), 993, Security::Tls),
            smtp: server(&format!("smtp.{host}"), 465, Security::Tls),
            auth,
            source: DiscoverySource::BuiltIn,
        };
        Ok(match domain.as_str() {
            "gmail.com" | "googlemail.com" => found(
                "Gmail",
                "gmail.com",
                AuthKind::OAuth2(OAuthProvider::Google),
            ),
            "outlook.com" | "hotmail.com" | "live.com" => found(
                "Outlook",
                "outlook.com",
                AuthKind::OAuth2(OAuthProvider::Microsoft),
            ),
            "fox.example" => Discovered {
                source: DiscoverySource::Autoconfig,
                ..found("Foxfactory", "fox.example", AuthKind::Password)
            },
            other => Discovered {
                source: DiscoverySource::Manual,
                ..found(other, other, AuthKind::Password)
            },
        })
    }

    async fn test_password(&self, _account: &Account, password: &str) -> Result<(), SetupError> {
        if password == DEMO_WRONG_PASSWORD {
            Err(SetupError("The server rejected the password".into()))
        } else {
            Ok(())
        }
    }

    async fn sign_in_oauth(
        &self,
        _account: &Account,
        _provider: OAuthProvider,
    ) -> Result<(), SetupError> {
        Ok(())
    }

    async fn finish(&self, account: Account, _password: Option<String>) -> Result<(), SetupError> {
        {
            let now = self.inner.clock.now();
            let mut d = self.inner.data();
            if d.accounts.iter().any(|a| a.id == account.id) {
                return Err(SetupError("This account is already added".into()));
            }
            d.add_account(account, &[], &[], now);
        }
        self.inner.announce_accounts();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::OpId;
    use tailbox_core::testing::FakeClock;

    fn demo(n: usize) -> DemoBackend {
        DemoBackend::new(
            Arc::new(FakeClock::at(Timestamp::from_secs(1_800_000_000))),
            n,
        )
    }

    fn drain(b: &DemoBackend) -> Vec<BackendEvent> {
        let rx = b.events();
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn startup_announces_accounts_and_folders() {
        let b = demo(3);
        let ev = drain(&b);
        let Some(BackendEvent::Action(Action::AccountsLoaded(a))) = ev.first() else {
            panic!("first event must be AccountsLoaded");
        };
        assert_eq!(a.len(), 3);
        let folders = ev
            .iter()
            .filter(|e| matches!(e, BackendEvent::Folders { .. }))
            .count();
        assert_eq!(folders, 3);
    }

    #[test]
    fn zero_accounts_is_empty() {
        let ev = drain(&demo(0));
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn sync_emits_one_batch_per_folder() {
        let b = demo(1);
        drain(&b);
        b.send(Effect::Sync(AccountId::new("personal")));
        let ev = drain(&b);
        let synced = ev
            .iter()
            .filter(|e| matches!(e, BackendEvent::Action(Action::HeadersSynced { .. })))
            .count();
        assert_eq!(synced, 7); // six standard folders plus "Receipts"
        let inbox = ev.iter().find_map(|e| match e {
            BackendEvent::Action(Action::HeadersSynced {
                mailbox, messages, ..
            }) if mailbox == "INBOX" => Some(messages.len()),
            _ => None,
        });
        assert_eq!(inbox, Some(PERSONAL.len()));
    }

    #[test]
    fn fetch_body_returns_text_and_attachments() {
        let b = demo(1);
        drain(&b);
        let id = MessageId::new(AccountId::new("personal"), "INBOX", 1, 2);
        b.send(Effect::FetchBody(id.clone()));
        let ev = drain(&b);
        let BackendEvent::Action(Action::BodyFetched(got, p)) = &ev[0] else {
            panic!("expected BodyFetched");
        };
        assert_eq!(got, &id);
        assert_eq!(p.attachments.len(), 1);
        assert!(p.text.contains("> Can you send"));
    }

    #[test]
    fn unknown_body_fails() {
        let b = demo(1);
        drain(&b);
        b.send(Effect::FetchBody(MessageId::new(
            AccountId::new("personal"),
            "INBOX",
            1,
            99,
        )));
        assert!(matches!(
            drain(&b)[0],
            BackendEvent::Action(Action::BodyFailed(..))
        ));
    }

    #[test]
    fn delete_moves_to_trash_after_execute() {
        let b = demo(1);
        drain(&b);
        let id = MessageId::new(AccountId::new("personal"), "INBOX", 1, 1);
        let op = tailbox_core::PendingOp {
            id: OpId(5),
            kind: OpKind::Delete,
            targets: vec![id.clone()],
            not_before: Timestamp::from_secs(0),
            attempts: 0,
        };
        b.send(Effect::EnqueueOp(op));
        b.send(Effect::ExecuteOp(OpId(5)));
        let ev = drain(&b);
        assert!(ev.contains(&Action::OpSucceeded(OpId(5)).into()));
        let d = b.inner.data();
        assert_eq!(
            d.rows[&(AccountId::new("personal"), "Trash".into())].len(),
            1
        );
        assert_eq!(
            d.rows[&(AccountId::new("personal"), "INBOX".into())].len(),
            PERSONAL.len() - 1
        );
    }

    #[test]
    fn cancel_drops_the_queued_op() {
        let b = demo(1);
        drain(&b);
        let id = MessageId::new(AccountId::new("personal"), "INBOX", 1, 1);
        b.send(Effect::EnqueueOp(tailbox_core::PendingOp {
            id: OpId(1),
            kind: OpKind::Archive,
            targets: vec![id],
            not_before: Timestamp::from_secs(0),
            attempts: 0,
        }));
        b.send(Effect::CancelOp(OpId(1)));
        b.send(Effect::ExecuteOp(OpId(1)));
        let d = b.inner.data();
        assert!(
            !d.rows
                .contains_key(&(AccountId::new("personal"), "Archive".into()))
        );
    }

    #[test]
    fn mark_read_and_star_change_flags() {
        let b = demo(1);
        drain(&b);
        let id = MessageId::new(AccountId::new("personal"), "INBOX", 1, 1);
        {
            let mut d = b.inner.data();
            d.apply_op(&OpKind::MarkRead(true), std::slice::from_ref(&id));
            d.apply_op(&OpKind::Star(true), std::slice::from_ref(&id));
            let f = d.rows[&(AccountId::new("personal"), "INBOX".into())][0].flags;
            assert!(f.contains(Flags::SEEN) && f.contains(Flags::FLAGGED));
            d.apply_op(&OpKind::MarkRead(false), std::slice::from_ref(&id));
            d.apply_op(&OpKind::Star(false), std::slice::from_ref(&id));
            let f = d.rows[&(AccountId::new("personal"), "INBOX".into())][0].flags;
            assert!(!f.contains(Flags::SEEN) && !f.contains(Flags::FLAGGED));
            // missing mailbox / uid are ignored
            d.apply_op(
                &OpKind::Delete,
                &[MessageId::new(AccountId::new("nope"), "INBOX", 1, 1)],
            );
            d.apply_op(
                &OpKind::Delete,
                &[MessageId::new(AccountId::new("personal"), "INBOX", 1, 999)],
            );
        }
    }

    #[test]
    fn misc_effects_are_answered_or_ignored() {
        let b = demo(1);
        drain(&b);
        b.send(Effect::Notify("x".into()));
        b.send(Effect::ShowError("x".into()));
        b.send(Effect::PersistSettings(
            tailbox_core::FeatureFlags::default(),
        ));
        b.send(Effect::LoadMore {
            view: View::Unified,
            before: None,
        });
        assert_eq!(drain(&b).len(), 1);
        b.send(Effect::LoadMore {
            view: View::mailbox(AccountId::new("personal"), "INBOX"),
            before: None,
        });
        assert!(!drain(&b).is_empty());
        b.send(Effect::RunSearch {
            query: tailbox_core::SearchQuery::default(),
            text: "q".into(),
        });
        assert!(matches!(
            drain(&b)[0],
            BackendEvent::Action(Action::SearchResults { .. })
        ));
        b.send(Effect::Send {
            id: tailbox_core::state::SendId(1),
            draft: Box::default(),
        });
        assert!(matches!(
            drain(&b)[0],
            BackendEvent::Action(Action::SendFinished(_))
        ));
        b.send(Effect::SaveDraft {
            account: AccountId::new("personal"),
            draft: Box::default(),
        });
        assert!(drain(&b).is_empty());
    }

    fn search_ids(b: &DemoBackend, text: &str) -> Vec<MessageId> {
        drain(b);
        b.send(Effect::RunSearch {
            query: tailbox_core::parse_query(text),
            text: text.into(),
        });
        let ev = drain(b);
        let Some(BackendEvent::Action(Action::SearchResults { ids, .. })) = ev.first() else {
            panic!("results first");
        };
        assert!(matches!(
            ev.get(1),
            Some(BackendEvent::Action(Action::SearchSummaries { messages, .. }))
                if messages.len() == ids.len()
        ));
        ids.clone()
    }

    #[test]
    fn demo_search_filters_like_the_real_index() {
        let b = demo(2);
        assert!(!search_ids(&b, "hike").is_empty());
        assert_eq!(search_ids(&b, "HIKE"), search_ids(&b, "hike"));
        assert!(!search_ids(&b, "from:maya hike").is_empty());
        assert!(!search_ids(&b, "subject:saturday").is_empty());
        assert!(search_ids(&b, "to:nobody@nowhere").is_empty());
        assert!(search_ids(&b, "hike from:kuba").is_empty());
        assert!(search_ids(&b, "xyzzy-no-such-word").is_empty());
        let with = search_ids(&b, "has:attachment");
        assert!(!with.is_empty());
        assert!(with.len() < search_ids(&b, "a").len());
        // dates: the demo mail is recent
        assert!(search_ids(&b, "before:2000-01-01").is_empty());
        assert!(!search_ids(&b, "after:2000-01-01 hike").is_empty());
        assert!(search_ids(&b, "after:2999-01-01 hike").is_empty());
    }

    fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn discovery_by_domain() {
        let b = demo(0);
        let s = b.setup();
        let g = block_on(s.discover("a@Gmail.com")).unwrap();
        assert_eq!(g.auth, AuthKind::OAuth2(OAuthProvider::Google));
        let o = block_on(s.discover("a@outlook.com")).unwrap();
        assert_eq!(o.auth, AuthKind::OAuth2(OAuthProvider::Microsoft));
        let f = block_on(s.discover("a@fox.example")).unwrap();
        assert_eq!(f.source, DiscoverySource::Autoconfig);
        let m = block_on(s.discover("a@small.example")).unwrap();
        assert_eq!(m.source, DiscoverySource::Manual);
        assert_eq!(m.imap.host, "imap.small.example");
        assert!(block_on(s.discover("nope")).is_err());
        assert!(block_on(s.discover("a@localhost")).is_err());
    }

    #[test]
    fn password_test_and_finish() {
        let b = demo(0);
        drain(&b);
        let s = b.setup();
        let acc = crate::testutil::account("new", "New");
        assert!(block_on(s.test_password(&acc, "secret")).is_ok());
        assert!(block_on(s.test_password(&acc, DEMO_WRONG_PASSWORD)).is_err());
        assert!(block_on(s.sign_in_oauth(&acc, OAuthProvider::Google)).is_ok());
        block_on(s.finish(acc.clone(), Some("secret".into()))).unwrap();
        let ev = drain(&b);
        assert!(matches!(&ev[0], BackendEvent::Action(Action::AccountsLoaded(a)) if a.len() == 1));
        let err = block_on(s.finish(acc, None)).unwrap_err();
        assert_eq!(err.to_string(), "This account is already added");
    }

    #[test]
    fn every_template_has_a_preview_within_the_limit() {
        for tm in PERSONAL.iter().chain(WORK).chain(FOX) {
            assert!(preview_of(tm.body).chars().count() <= tailbox_core::PREVIEW_MAX_CHARS);
        }
        assert!(format!("{:?}", demo(1)).contains("DemoBackend"));
    }
}
