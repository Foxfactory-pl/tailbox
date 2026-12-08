//! Folder roles: SPECIAL-USE first, then a localized name heuristic (DESIGN.md §2.5 step 2).

use tailbox_core::{MailboxRole, RemoteMailbox};

/// Lowercase folder names (last path component) per role. Covers English, Polish, German,
/// French, Spanish, Italian, Dutch, Portuguese, Czech and the common provider spellings.
const NAMES: &[(MailboxRole, &[&str])] = &[
    (
        MailboxRole::Sent,
        &[
            "sent",
            "sent items",
            "sent mail",
            "sent messages",
            "wysłane",
            "wyslane",
            "elementy wysłane",
            "gesendet",
            "gesendete elemente",
            "gesendete objekte",
            "envoyés",
            "envoyes",
            "éléments envoyés",
            "enviados",
            "elementos enviados",
            "inviati",
            "posta inviata",
            "verzonden",
            "verzonden items",
            "odeslané",
            "odeslana",
        ],
    ),
    (
        MailboxRole::Drafts,
        &[
            "drafts",
            "draft",
            "kopie robocze",
            "robocze",
            "entwürfe",
            "entwurfe",
            "brouillons",
            "borradores",
            "bozze",
            "concepten",
            "rascunhos",
            "koncepty",
        ],
    ),
    (
        MailboxRole::Trash,
        &[
            "trash",
            "deleted",
            "deleted items",
            "deleted messages",
            "bin",
            "kosz",
            "elementy usunięte",
            "usunięte",
            "papierkorb",
            "gelöschte elemente",
            "corbeille",
            "éléments supprimés",
            "papelera",
            "elementos eliminados",
            "cestino",
            "posta eliminata",
            "prullenbak",
            "verwijderde items",
            "lixo",
            "lixeira",
            "koš",
        ],
    ),
    (
        MailboxRole::Junk,
        &[
            "junk",
            "spam",
            "junk e-mail",
            "junk email",
            "junk mail",
            "bulk mail",
            "wiadomości-śmieci",
            "śmieci",
            "smieci",
            "niechciane",
            "spam-verdacht",
            "courrier indésirable",
            "indésirables",
            "correo no deseado",
            "posta indesiderata",
            "ongewenste e-mail",
            "lixo eletrônico",
            "nevyžádaná pošta",
        ],
    ),
    (
        MailboxRole::Archive,
        &[
            "archive", "archives", "archiwum", "archiv", "archivio", "archivo", "archief",
            "arquivo", "all mail",
        ],
    ),
];

/// Guess a role from a folder path. `INBOX` (any case) is the inbox; otherwise the last path
/// component (split on `/` or `.`) is looked up in the localized name table.
///
/// ```
/// use tailbox_core::MailboxRole;
/// use tailbox_sync::roles::guess_role;
/// assert_eq!(guess_role("INBOX"), Some(MailboxRole::Inbox));
/// assert_eq!(guess_role("INBOX.Wysłane"), Some(MailboxRole::Sent));
/// assert_eq!(guess_role("[Gmail]/Spam"), Some(MailboxRole::Junk));
/// assert_eq!(guess_role("Projects/2024"), None);
/// ```
pub fn guess_role(path: &str) -> Option<MailboxRole> {
    if path.eq_ignore_ascii_case("inbox") {
        return Some(MailboxRole::Inbox);
    }
    let last = path
        .rsplit(['/', '.'])
        .next()
        .unwrap_or(path)
        .trim()
        .to_lowercase();
    NAMES
        .iter()
        .find(|(_, names)| names.contains(&last.as_str()))
        .map(|(role, _)| *role)
}

/// Final roles for a folder listing, as `(path, role)` in listing order.
///
/// Precedence: the account's `special_folders` overrides, then SPECIAL-USE, then the name
/// heuristic. Each of Sent, Drafts, Trash, Junk and Archive is given to at most one folder
/// (overrides and SPECIAL-USE win over guesses; among guesses the first listed wins), so a
/// stray `Old/Sent` does not compete with the real Sent folder. `\Noselect` folders are
/// skipped.
///
/// ```
/// use tailbox_core::{MailboxRole, RemoteMailbox};
/// use tailbox_sync::roles::assign_roles;
/// let list = vec![
///     RemoteMailbox { path: "INBOX".into(), role: None, selectable: true },
///     RemoteMailbox { path: "Kosz".into(), role: None, selectable: true },
/// ];
/// let roles = assign_roles(&list, &[]);
/// assert_eq!(roles[1], ("Kosz".to_owned(), MailboxRole::Trash));
/// ```
pub fn assign_roles(
    list: &[RemoteMailbox],
    overrides: &[(MailboxRole, String)],
) -> Vec<(String, MailboxRole)> {
    let selectable: Vec<&RemoteMailbox> = list.iter().filter(|m| m.selectable).collect();
    let explicit = |m: &RemoteMailbox| -> Option<MailboxRole> {
        overrides
            .iter()
            .find(|(_, p)| p == &m.path)
            .map(|(r, _)| *r)
            .or(m.role)
    };
    let taken: Vec<MailboxRole> = selectable
        .iter()
        .filter_map(|m| explicit(m))
        .chain(overrides.iter().map(|(r, _)| *r))
        .filter(|r| !matches!(r, MailboxRole::Other | MailboxRole::Inbox))
        .collect();
    let mut guessed: Vec<MailboxRole> = Vec::new();
    selectable
        .iter()
        .map(|m| {
            let role = explicit(m).unwrap_or_else(|| match guess_role(&m.path) {
                Some(MailboxRole::Inbox) => MailboxRole::Inbox,
                Some(r) if !taken.contains(&r) && !guessed.contains(&r) => {
                    guessed.push(r);
                    r
                }
                _ => MailboxRole::Other,
            });
            (m.path.clone(), role)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mb(path: &str, role: Option<MailboxRole>) -> RemoteMailbox {
        RemoteMailbox {
            path: path.into(),
            role,
            selectable: true,
        }
    }

    #[test]
    fn heuristic_table() {
        let cases = [
            ("inbox", Some(MailboxRole::Inbox)),
            ("Sent Items", Some(MailboxRole::Sent)),
            ("INBOX/Elementy wysłane", Some(MailboxRole::Sent)),
            ("Kopie robocze", Some(MailboxRole::Drafts)),
            ("Kosz", Some(MailboxRole::Trash)),
            ("INBOX.Spam", Some(MailboxRole::Junk)),
            ("Archiwum", Some(MailboxRole::Archive)),
            ("[Gmail]/All Mail", Some(MailboxRole::Archive)),
            ("Papierkorb", Some(MailboxRole::Trash)),
            ("Faktury", None),
        ];
        for (path, want) in cases {
            assert_eq!(guess_role(path), want, "{path}");
        }
    }

    #[test]
    fn precedence_and_uniqueness() {
        let list = vec![
            mb("INBOX", Some(MailboxRole::Inbox)),
            mb("Sent", None),
            mb("Old/Sent", None),
            mb("Trash", None),
            mb("Bin", Some(MailboxRole::Trash)),
            mb("Mine", None),
            mb("Kosz", None),
            RemoteMailbox {
                path: "Parent".into(),
                role: None,
                selectable: false,
            },
        ];
        let roles = assign_roles(&list, &[(MailboxRole::Archive, "Mine".into())]);
        let role_of = |p: &str| roles.iter().find(|(x, _)| x == p).map(|(_, r)| *r);
        assert_eq!(role_of("INBOX"), Some(MailboxRole::Inbox));
        assert_eq!(role_of("Sent"), Some(MailboxRole::Sent));
        assert_eq!(role_of("Old/Sent"), Some(MailboxRole::Other));
        assert_eq!(role_of("Trash"), Some(MailboxRole::Other)); // SPECIAL-USE "Bin" wins
        assert_eq!(role_of("Bin"), Some(MailboxRole::Trash));
        assert_eq!(role_of("Mine"), Some(MailboxRole::Archive));
        assert_eq!(role_of("Kosz"), Some(MailboxRole::Other));
        assert_eq!(role_of("Parent"), None);
        assert_eq!(roles.len(), 7);
    }
}
