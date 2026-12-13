//! The three fixed lists in the sidebar: Inbox (everything unread), Chats and Mail.

use birdsong_core::AccountKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    /// Every unread conversation, mail and chats together.
    Inbox,
    /// Every chat conversation, read and unread.
    Chats,
    /// Every mail thread, read and unread.
    Mail,
}

impl View {
    pub const ALL: [View; 3] = [View::Inbox, View::Chats, View::Mail];

    pub fn name(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Chats => "Chats",
            Self::Mail => "Mail",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Chats => "message-circle",
            Self::Mail => "mail",
        }
    }

    /// Whether conversations of an account of this kind belong in the view.
    pub fn contains(self, kind: AccountKind) -> bool {
        match self {
            Self::Inbox => true,
            Self::Chats => kind != AccountKind::Email,
            Self::Mail => kind == AccountKind::Email,
        }
    }

    /// The accounts the view reads from; `None` for all of them.
    pub fn resolve(self, accounts: &[(String, AccountKind)]) -> Option<Vec<String>> {
        match self {
            Self::Inbox => None,
            _ => Some(accounts.iter().filter(|(_, kind)| self.contains(*kind)).map(|(id, _)| id.clone()).collect()),
        }
    }

    /// The view that lists every conversation of this kind.
    pub fn for_kind(kind: AccountKind) -> Self {
        if kind == AccountKind::Email { Self::Mail } else { Self::Chats }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_resolve_to_account_sets() {
        let a: Vec<(String, AccountKind)> = vec![
            ("work-mail".into(), AccountKind::Email),
            ("beeper".into(), AccountKind::Matrix),
            ("imessage".into(), AccountKind::Matrix),
            ("home-mail".into(), AccountKind::Email),
        ];
        assert_eq!(View::Inbox.resolve(&a), None);
        assert_eq!(View::Chats.resolve(&a), Some(vec!["beeper".into(), "imessage".into()]));
        assert_eq!(View::Mail.resolve(&a), Some(vec!["work-mail".into(), "home-mail".into()]));
        assert_eq!(View::Mail.resolve(&[]), Some(vec![]));
        assert_eq!(View::for_kind(AccountKind::Email), View::Mail);
        assert_eq!(View::for_kind(AccountKind::Matrix), View::Chats);
    }
}
