//! Which channels `/nu` works in (`NU_BOT_CHANNELS`).

/// `NU_BOT_CHANNELS` when it isn't set.
pub const DEFAULT: &str = "nu-bot";

/// The channels `/nu` works in.
#[derive(Debug, Clone, PartialEq)]
pub enum Channels {
    /// Every channel, and direct messages.
    Any,
    /// Only these channels, by name (without the `#`, lowercase) or ID.
    Only(Vec<String>),
}

impl Channels {
    /// Read a comma-separated list of channel names or IDs, such as
    /// `nu-bot, 123456789012345678`. `*` means any channel. `None` if
    /// the list is empty.
    pub fn parse(list: &str) -> Option<Self> {
        let entries: Vec<String> = list
            .split(',')
            .map(|entry| entry.trim().trim_start_matches('#').to_lowercase())
            .filter(|entry| !entry.is_empty())
            .collect();
        if entries.iter().any(|entry| entry == "*") {
            Some(Self::Any)
        } else if entries.is_empty() {
            None
        } else {
            Some(Self::Only(entries))
        }
    }

    /// Whether `/nu` works in a channel. `thread_parent` is the channel a
    /// thread belongs to, for threads only. A thread's own name doesn't count
    /// (anyone can name a thread `nu-bot`); its channel does when that's
    /// listed by ID.
    pub fn allow(&self, id: u64, name: Option<&str>, thread_parent: Option<u64>) -> bool {
        let Self::Only(entries) = self else {
            return true;
        };
        let id = id.to_string();
        let parent = thread_parent.map(|parent| parent.to_string());
        let name = name.filter(|_| thread_parent.is_none());
        entries.iter().any(|entry| {
            *entry == id
                || parent.as_ref() == Some(entry)
                || name.is_some_and(|name| name.eq_ignore_ascii_case(entry))
        })
    }

    /// The channels, as Discord shows them in a message: `#nu-bot`, and
    /// `<#ID>` (which Discord turns into the channel's name).
    pub fn describe(&self) -> String {
        let Self::Only(entries) = self else {
            return "any channel".into();
        };
        let channels: Vec<String> = entries
            .iter()
            .map(|entry| match entry.bytes().all(|b| b.is_ascii_digit()) {
                true => format!("<#{entry}>"),
                false => format!("#{entry}"),
            })
            .collect();
        channels.join(" or ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(entries: &[&str]) -> Option<Channels> {
        Some(Channels::Only(
            entries.iter().map(|e| e.to_string()).collect(),
        ))
    }

    #[test]
    fn parses_lists() {
        assert_eq!(Channels::parse(DEFAULT), only(&["nu-bot"]));
        assert_eq!(Channels::parse("#Nu-Bot"), only(&["nu-bot"]));
        assert_eq!(
            Channels::parse(" nu-bot , 123,, #nu-test "),
            only(&["nu-bot", "123", "nu-test"])
        );
        assert_eq!(Channels::parse("*"), Some(Channels::Any));
        assert_eq!(Channels::parse("nu-bot, *"), Some(Channels::Any));
        assert_eq!(Channels::parse(""), None);
        assert_eq!(Channels::parse(" , #"), None);
    }

    #[test]
    fn allows_only_the_listed_channels() {
        let channels = Channels::parse("nu-bot, 123").unwrap();
        // By name, in any case.
        assert!(channels.allow(1, Some("nu-bot"), None));
        assert!(channels.allow(1, Some("NU-BOT"), None));
        assert!(!channels.allow(1, Some("general"), None));
        // By ID.
        assert!(channels.allow(123, Some("renamed"), None));
        assert!(!channels.allow(1234, None, None));
        // Direct messages have no name.
        assert!(!channels.allow(1, None, None));
        // Threads: by their channel's ID, never by their own name.
        assert!(channels.allow(7, Some("a thread"), Some(123)));
        assert!(!channels.allow(7, Some("nu-bot"), Some(456)));

        let any = Channels::parse("*").unwrap();
        assert!(any.allow(1, None, None));
        assert!(any.allow(1, Some("general"), Some(2)));
    }

    #[test]
    fn describes_the_channels() {
        assert_eq!(Channels::parse("nu-bot").unwrap().describe(), "#nu-bot");
        assert_eq!(
            Channels::parse("nu-bot,123").unwrap().describe(),
            "#nu-bot or <#123>"
        );
        assert_eq!(Channels::parse("*").unwrap().describe(), "any channel");
    }
}
