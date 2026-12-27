//! From the crate's `Message` to what our tables hold. No SQL here.

use std::collections::BTreeSet;

use imessage_database::{
    message_types::{
        edited::EditStatus,
        expressives::{BubbleEffect, Expressive, ScreenEffect},
        text_effects::{animation::Animation, style::Style, text_effect::TextEffect},
        url::URLMessage,
        variants::{BalloonProvider, Tapback, TapbackAction, Variant},
    },
    rusqlite::Connection,
    tables::messages::{
        Message,
        models::{AttributedRange, BubbleComponent, GroupAction, SharedLocation},
    },
    util::{
        dates::{TIMESTAMP_FACTOR, to_utc},
        plist::parse_ns_keyed_archiver,
    },
};

/// A message, ready for our tables.
pub(crate) struct Parsed {
    pub sent_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub read_at_ms: Option<i64>,
    pub edited_at_ms: Option<i64>,
    pub is_from_me: bool,
    /// The message was edited or unsent, but we can't tell how.
    pub unknown_edit: bool,
    pub content: Content,
}

pub(crate) enum Content {
    Reaction(Reaction),
    Message(Box<Body>),
}

pub(crate) struct Reaction {
    pub target_guid: String,
    pub target_part: i64,
    pub kind: &'static str,
    pub emoji: Option<String>,
    pub is_removal: bool,
    /// A sticker put on the bubble, not used as a reaction.
    pub is_placed: bool,
}

pub(crate) struct Body {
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
    pub effect: Option<String>,
    /// What happened, if `kind` is `announcement`.
    pub event: Option<Event>,
}

pub(crate) struct Event {
    pub kind: &'static str,
    /// Apple's handle ROWID of who was added or removed. 0 is me.
    pub about: Option<i64>,
    pub name: Option<String>,
}

pub(crate) struct Part {
    pub kind: &'static str,
    pub text: Option<String>,
    pub is_edited: bool,
    pub revisions: Vec<Revision>,
    pub attachment_guids: Vec<String>,
    pub spans: Vec<Span>,
}

/// A stretch of a bubble's text, in characters, or a custom emoji in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
    pub value: Option<String>,
    pub attachment_guid: Option<String>,
}

pub(crate) struct Revision {
    pub edited_at_ms: Option<i64>,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Link {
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
fn strip(text: &str) -> String {
    text.replace(['\u{FFFC}', '\u{FFFD}'], "")
}

/// The same, or `None` if that leaves nothing to read.
fn clean(text: &str) -> Option<String> {
    let text = strip(text);
    (!text.trim().is_empty()).then_some(text)
}

pub(crate) fn parse(src: &Connection, message: &Message) -> Result<Parsed, String> {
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
        // The crate gives both kinds the same name.
        is_placed: message.associated_message_type == Some(1000),
    })
}

fn kind(message: &Message) -> (&'static str, Option<Event>) {
    if let Variant::Tapback(..) | Variant::Vote | Variant::PollUpdate | Variant::Unknown(_) =
        message.variant()
    {
        return ("other", None);
    }
    match event(message) {
        Some(event) => ("announcement", Some(event)),
        None if message.item_type != 0 => ("other", None),
        None => ("message", None),
    }
}

/// The crate's `get_announcement` counts unsent messages too, which stay
/// messages, and leaves out SharePlay and locations.
fn event(message: &Message) -> Option<Event> {
    let mut about = None;
    let mut name = None;
    let kind = match message.group_action() {
        Some(GroupAction::ParticipantAdded(who)) => {
            about = Some(who.into());
            "added"
        }
        Some(GroupAction::ParticipantRemoved(who)) => {
            about = Some(who.into());
            "removed"
        }
        Some(GroupAction::ParticipantLeft) => "left",
        Some(GroupAction::NameChange(new)) => {
            name = clean(new);
            "renamed"
        }
        Some(GroupAction::GroupIconChanged) => "photo_changed",
        Some(GroupAction::GroupIconRemoved) => "photo_removed",
        Some(GroupAction::ChatBackgroundChanged) => "background_changed",
        Some(GroupAction::ChatBackgroundRemoved) => "background_removed",
        Some(GroupAction::PhoneNumberChanged(_)) => "number_changed",
        // A new name, but none given. The crate skips these.
        None if message.item_type == 2 => "renamed",
        None if message.is_kept_audio_message() => "audio_kept",
        None if message.is_shareplay() => "shareplay",
        None => match message.shared_location_kind()? {
            SharedLocation::Started => "location_started",
            SharedLocation::Stopped => "location_stopped",
        },
    };
    Some(Event { kind, about, name })
}

fn effect(message: &Message) -> Option<String> {
    let name = match message.get_expressive() {
        Expressive::None | Expressive::Unknown("") => return None,
        Expressive::Unknown(id) => id,
        Expressive::Bubble(BubbleEffect::Slam) => "slam",
        Expressive::Bubble(BubbleEffect::Loud) => "loud",
        Expressive::Bubble(BubbleEffect::Gentle) => "gentle",
        Expressive::Bubble(BubbleEffect::InvisibleInk) => "invisible_ink",
        Expressive::Screen(ScreenEffect::Confetti) => "confetti",
        Expressive::Screen(ScreenEffect::Echo) => "echo",
        Expressive::Screen(ScreenEffect::Fireworks) => "fireworks",
        Expressive::Screen(ScreenEffect::Balloons) => "balloons",
        Expressive::Screen(ScreenEffect::Heart) => "heart",
        Expressive::Screen(ScreenEffect::Lasers) => "lasers",
        Expressive::Screen(ScreenEffect::ShootingStar) => "shooting_star",
        Expressive::Screen(ScreenEffect::Sparkles) => "sparkles",
        Expressive::Screen(ScreenEffect::Spotlight) => "spotlight",
    };
    Some(name.to_owned())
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
            spans: vec![],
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
                spans: vec![],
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

    let (kind, event) = kind(message);
    Ok(Body {
        kind,
        event,
        effect: effect(message).filter(|_| !is_unsent),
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
    let mut end = 0;
    for range in ranges {
        let piece = strip(text.get(range.start..range.end).unwrap_or_default());
        let start = end;
        end += piece.chars().count();
        words.push_str(&piece);
        let mut span = |kind, value| {
            part.spans.push(Span {
                start,
                end,
                kind,
                value,
                attachment_guid: None,
            });
        };
        for effect in range.effects.iter().filter(|_| end > start) {
            match effect {
                TextEffect::Styles(styles) => {
                    for style in styles {
                        span(style_name(style), None);
                    }
                }
                TextEffect::Animated(animation) => {
                    span("animation", Some(animation_name(animation)));
                }
                TextEffect::Link(url) => span("link", Some(url.clone())),
                TextEffect::Mention(address) => span("mention", Some(address.clone())),
                // What Apple detected, such as a flight. Still in the raw row.
                _ => {}
            }
        }
        if let Some(meta) = &range.attachment {
            part.attachment_guids.extend(meta.guid.clone());
            // Custom emoji are attachments too, but sit in a line of text.
            if range.emoji_image {
                part.spans.push(Span {
                    start,
                    end: start,
                    kind: "emoji",
                    value: None,
                    attachment_guid: meta.guid.clone(),
                });
            } else {
                part.kind = "attachment";
            }
        }
    }
    part.text = clean(&words);
    if part.text.is_none() {
        // Only spaces, which we don't save.
        part.spans.retain(|span| span.kind == "emoji");
        for span in &mut part.spans {
            (span.start, span.end) = (0, 0);
        }
    }
}

fn style_name(style: &Style) -> &'static str {
    match style {
        Style::Bold => "bold",
        Style::Italic => "italic",
        Style::Underline => "underline",
        Style::Strikethrough => "strikethrough",
    }
}

fn animation_name(animation: &Animation) -> String {
    match animation {
        Animation::Big => "big",
        Animation::Small => "small",
        Animation::Shake => "shake",
        Animation::Nod => "nod",
        Animation::Explode => "explode",
        Animation::Ripple => "ripple",
        Animation::Bloom => "bloom",
        Animation::Jitter => "jitter",
        Animation::Unknown(id) => return id.to_string(),
    }
    .to_owned()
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
