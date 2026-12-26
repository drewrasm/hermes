//! From the crate's `Message` to what our tables hold. No SQL here.

use std::collections::BTreeSet;

use imessage_database::{
    message_types::{
        edited::EditStatus,
        text_effects::text_effect::TextEffect,
        url::URLMessage,
        variants::{BalloonProvider, Tapback, TapbackAction, Variant},
    },
    rusqlite::Connection,
    tables::messages::{
        Message,
        models::{AttributedRange, BubbleComponent},
    },
    util::{
        dates::{TIMESTAMP_FACTOR, to_utc},
        plist::parse_ns_keyed_archiver,
    },
};

/// A message, ready for our tables.
pub(super) struct Parsed {
    pub sent_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub read_at_ms: Option<i64>,
    pub edited_at_ms: Option<i64>,
    pub is_from_me: bool,
    /// The message was edited or unsent, but we can't tell how.
    pub unknown_edit: bool,
    pub content: Content,
}

pub(super) enum Content {
    Reaction(Reaction),
    Message(Box<Body>),
}

pub(super) struct Reaction {
    pub target_guid: String,
    pub target_part: i64,
    pub kind: &'static str,
    pub emoji: Option<String>,
    pub is_removal: bool,
}

pub(super) struct Body {
    pub kind: &'static str,
    pub text: Option<String>,
    pub subject: Option<String>,
    pub service: Option<String>,
    pub reply_to_guid: Option<String>,
    pub reply_to_part: Option<i64>,
    pub is_edited: bool,
    /// Every bubble was unsent.
    pub is_unsent: bool,
    pub parts: Vec<Part>,
    pub links: Vec<Link>,
}

pub(super) struct Part {
    pub kind: &'static str,
    pub text: Option<String>,
    pub is_edited: bool,
    pub revisions: Vec<Revision>,
    pub attachment_guids: Vec<String>,
}

pub(super) struct Revision {
    pub edited_at_ms: Option<i64>,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub url: String,
    pub host: Option<String>,
    pub title: Option<String>,
}

impl Parsed {
    /// The whole message was unsent.
    pub fn is_unsent(&self) -> bool {
        matches!(&self.content, Content::Message(body) if body.is_unsent)
    }

    /// How many bubbles were unsent.
    pub fn unsent_parts(&self) -> i64 {
        match &self.content {
            Content::Reaction(_) => 0,
            Content::Message(body) => {
                body.parts.iter().filter(|p| p.kind == "unsent").count() as i64
            }
        }
    }
}

/// Unix milliseconds. The crate knows which dates are in seconds and which in
/// nanoseconds but drops the fraction, which orders messages sent close together.
fn millis(stamp: i64) -> Result<i64, String> {
    let time = to_utc(stamp).map_err(|_| "date: out of range".to_owned())?;
    let seconds_only = time.timestamp()
        == stamp.saturating_add(imessage_database::util::dates::MESSAGES_EPOCH_UNIX_SECS);
    let fraction = if seconds_only {
        0
    } else {
        stamp % TIMESTAMP_FACTOR / 1_000_000
    };
    Ok(time.timestamp_millis() + fraction)
}

/// Apple writes 0 for "never".
fn optional_millis(stamp: i64) -> Result<Option<i64>, String> {
    if stamp == 0 {
        Ok(None)
    } else {
        millis(stamp).map(Some)
    }
}

/// Drop the characters Apple puts where attachments and apps go.
fn clean(text: &str) -> Option<String> {
    let text = text.replace(['\u{FFFC}', '\u{FFFD}'], "");
    (!text.trim().is_empty()).then_some(text)
}

pub(super) fn parse(src: &Connection, message: &Message) -> Result<Parsed, String> {
    let content = match reaction(message) {
        Some(reaction) => Content::Reaction(reaction),
        None => Content::Message(Box::new(body(src, message)?)),
    };
    Ok(Parsed {
        sent_at_ms: millis(message.date)?,
        delivered_at_ms: optional_millis(message.date_delivered)?,
        read_at_ms: optional_millis(message.date_read)?,
        edited_at_ms: optional_millis(message.date_edited)?,
        is_from_me: message.is_from_me(),
        unknown_edit: message.is_edited() && message.edited_parts.is_none(),
        content,
    })
}

fn reaction(message: &Message) -> Option<Reaction> {
    let Variant::Tapback(part, action, tapback) = message.variant() else {
        return None;
    };
    // One we can't match to a message is kept as `other`.
    let (_, target) = message.clean_associated_guid()?;
    let (kind, emoji) = match tapback {
        Tapback::Loved => ("loved", None),
        Tapback::Liked => ("liked", None),
        Tapback::Disliked => ("disliked", None),
        Tapback::Laughed => ("laughed", None),
        Tapback::Emphasized => ("emphasized", None),
        Tapback::Questioned => ("questioned", None),
        Tapback::Emoji(emoji) => ("emoji", emoji.map(str::to_owned)),
        Tapback::Sticker => ("sticker", None),
    };
    Some(Reaction {
        target_guid: target.to_owned(),
        target_part: part as i64,
        kind,
        emoji,
        is_removal: action == TapbackAction::Removed,
    })
}

fn kind(message: &Message) -> &'static str {
    match message.variant() {
        Variant::Tapback(..) | Variant::Vote | Variant::PollUpdate | Variant::Unknown(_) => "other",
        // `is_announcement` counts unsent messages too, which stay messages.
        _ if message.group_action().is_some()
            || message.is_kept_audio_message()
            || message.is_shareplay()
            || message.shared_location_kind().is_some() =>
        {
            "announcement"
        }
        _ if message.item_type != 0 => "other",
        _ => "message",
    }
}

fn body(src: &Connection, message: &Message) -> Result<Body, String> {
    let text = message.text.as_deref().unwrap_or_default();
    // The crate also says yes when it found no bubbles at all. We delete
    // content on the strength of this, so be sure.
    let is_unsent = message.is_fully_unsent()
        && message
            .edited_parts
            .as_ref()
            .is_some_and(|edited| !edited.parts.is_empty());

    let mut parts = Vec::with_capacity(message.components.len());
    let mut urls = Vec::new();
    for (index, component) in message.components.iter().enumerate() {
        let mut part = Part {
            kind: "text",
            text: None,
            is_edited: false,
            revisions: vec![],
            attachment_guids: vec![],
        };
        match component {
            BubbleComponent::Retracted => part.kind = "unsent",
            BubbleComponent::App => part.kind = "app",
            BubbleComponent::Run(ranges) => {
                read_ranges(text, ranges, &mut part);
                urls.extend(web_links(ranges));
            }
        }
        if part.kind != "unsent"
            && let Some(edited) = message.edited_parts.as_ref().and_then(|e| e.part(index))
            && edited.status == EditStatus::Edited
        {
            part.is_edited = true;
            for event in &edited.edit_history {
                if let Some(text) = clean(&event.text) {
                    part.revisions.push(Revision {
                        edited_at_ms: optional_millis(event.date)?,
                        text,
                    });
                }
            }
            // Apple's history ends with the text as it is now.
            if part.revisions.last().map(|last| &last.text) == part.text.as_ref() {
                part.revisions.pop();
            }
        }
        parts.push(part);
    }
    if is_unsent {
        // Whatever Apple still has in there, the sender took it back.
        for part in &mut parts {
            *part = Part {
                kind: "unsent",
                text: None,
                is_edited: false,
                revisions: vec![],
                attachment_guids: vec![],
            };
        }
        urls.clear();
    }

    let mut links: Vec<Link> = Vec::new();
    if !is_unsent && message.is_url() {
        links.extend(preview(src, message));
    }
    for url in urls {
        if !links.iter().any(|link| link.url == url) {
            links.push(Link {
                host: host(&url),
                url,
                title: None,
            });
        }
    }

    Ok(Body {
        kind: kind(message),
        text: clean(text).filter(|_| !is_unsent),
        subject: message
            .subject
            .as_deref()
            .and_then(clean)
            .filter(|_| !is_unsent),
        service: message.service.clone(),
        reply_to_guid: message.thread_originator_guid.clone(),
        reply_to_part: message.thread_originator_guid.as_ref().map(|_| {
            // "0:0:17": the bubble, then where its text starts and ends.
            message
                .thread_originator_part
                .as_deref()
                .and_then(|part| part.split(':').next()?.parse().ok())
                .unwrap_or(0)
        }),
        is_edited: parts.iter().any(|part| part.is_edited),
        is_unsent,
        parts,
        links,
    })
}

fn read_ranges(text: &str, ranges: &[AttributedRange], part: &mut Part) {
    let mut words = String::new();
    for range in ranges {
        words.push_str(text.get(range.start..range.end).unwrap_or_default());
        if let Some(meta) = &range.attachment {
            part.attachment_guids.extend(meta.guid.clone());
            // Custom emoji are attachments too, but sit in a line of text.
            if !range.emoji_image {
                part.kind = "attachment";
            }
        }
    }
    part.text = clean(&words);
}

fn web_links(ranges: &[AttributedRange]) -> BTreeSet<String> {
    ranges
        .iter()
        .flat_map(|range| &range.effects)
        .filter_map(|effect| match effect {
            // Phone numbers and email addresses are links too.
            TextEffect::Link(url) if host(url).is_some() => Some(url.clone()),
            _ => None,
        })
        .collect()
}

/// The link in a message that shows a preview.
fn preview(src: &Connection, message: &Message) -> Option<Link> {
    let payload = message
        .payload_data(src)
        .and_then(|payload| parse_ns_keyed_archiver(&payload).ok());
    let details = payload
        .as_ref()
        .and_then(|payload| URLMessage::from_map(payload).ok())
        .unwrap_or_default();
    // Without a usable preview, the text is still the link.
    let text = message.text.as_deref().and_then(clean);
    let url = details
        .get_url()
        .or(text.as_deref())
        .map(str::trim)
        .filter(|url| !url.contains(char::is_whitespace))?;
    Some(Link {
        host: host(url),
        title: details.title.and_then(clean),
        url: url.to_owned(),
    })
}

/// The host of a web address, or `None` for anything else.
fn host(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_keep_their_milliseconds() {
        // 2001-01-01 plus one day, in Apple's old and new units.
        assert_eq!(millis(86_400), Ok((978_307_200 + 86_400) * 1000));
        assert_eq!(
            millis(700_000_000_123_456_789),
            Ok((978_307_200 + 700_000_000) * 1000 + 123)
        );
        assert_eq!(optional_millis(0), Ok(None));
    }

    #[test]
    fn hosts_come_from_web_addresses_only() {
        for (url, expected) in [
            ("https://Example.com/menu?x=1", Some("example.com")),
            ("http://user@example.com:8080#top", Some("example.com")),
            ("mailto:sam@example.com", None),
            ("tel:+15550100", None),
            ("https:///nothing", None),
        ] {
            assert_eq!(host(url).as_deref(), expected, "{url}");
        }
    }
}
