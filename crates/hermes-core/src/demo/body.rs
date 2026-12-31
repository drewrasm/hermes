//! Writes message bodies the way Apple does: an `NSAttributedString` in the
//! `typedstream` format. The crate only reads them.

/// What a piece of a body is, besides its text.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Mark<'a> {
    /// Which bubble it is in. Every piece needs one.
    Part(i64),
    /// An attachment, by its guid. The text of the piece is [`FILE`].
    File(&'a str),
    /// Together with `File`: a custom emoji.
    Emoji,
    Bold,
    Italic,
    Underline,
    Strikethrough,
    /// Apple's number for a text animation.
    Animation(i64),
    /// Someone's phone number or email.
    Mention(&'a str),
    Link(&'a str),
}

/// The character that stands for a file.
pub(crate) const FILE: &str = "\u{fffc}";

/// The first reference to something written before. It counts up from there.
const FIRST_REFERENCE: u8 = 0x92;
const NEW: u8 = 0x84;
const END: u8 = 0x86;

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    /// Type codes and class names, which are written once and then referred to.
    strings: Vec<String>,
    /// Objects and classes are numbered together. Only classes, numbers and the
    /// type of a number are ever referred to again, so the rest has no name.
    objects: Vec<Option<String>>,
}

pub(crate) fn body(pieces: &[(&str, &[Mark<'_>])]) -> Vec<u8> {
    let mut to = Writer::default();
    to.out.extend(b"\x04\x0bstreamtyped\x81\xe8\x03");
    to.begin(&[
        ("NSMutableAttributedString", 0),
        ("NSAttributedString", 0),
        ("NSObject", 0),
    ]);
    let text: String = pieces.iter().map(|(text, _)| *text).collect();
    to.text(
        &[("NSMutableString", 1), ("NSString", 1), ("NSObject", 0)],
        &text,
    );
    for (index, (text, marks)) in pieces.iter().enumerate() {
        to.string("iI");
        to.int(index as i64 + 1);
        to.int(text.encode_utf16().count() as i64);
        to.begin(&[("NSDictionary", 0), ("NSObject", 0)]);
        to.string("i");
        to.int(marks.len() as i64);
        for mark in *marks {
            to.mark(mark);
        }
        to.out.push(END);
    }
    to.out.push(END);
    to.out
}

impl Writer {
    fn mark(&mut self, mark: &Mark<'_>) {
        let (key, number) = match mark {
            Mark::Part(part) => ("__kIMMessagePartAttributeName", *part),
            Mark::Emoji => ("__kIMEmojiImageAttributeName", 1),
            Mark::Bold => ("__kIMTextBoldAttributeName", 1),
            Mark::Italic => ("__kIMTextItalicAttributeName", 1),
            Mark::Underline => ("__kIMTextUnderlineAttributeName", 1),
            Mark::Strikethrough => ("__kIMTextStrikethroughAttributeName", 1),
            Mark::Animation(id) => ("__kIMTextEffectAttributeName", *id),
            Mark::File(guid) => {
                self.plain_text("__kIMFileTransferGUIDAttributeName");
                return self.plain_text(guid);
            }
            Mark::Mention(address) => {
                self.plain_text("__kIMMentionConfirmedMention");
                return self.plain_text(address);
            }
            Mark::Link(url) => {
                self.plain_text("__kIMLinkAttributeName");
                self.begin(&[("NSURL", 0), ("NSObject", 0)]);
                self.string("c");
                self.int(0);
                self.plain_text(url);
                return self.out.push(END);
            }
        };
        self.plain_text(key);
        self.number(number);
    }

    /// Start an object, given its class and the classes that one is based on.
    fn begin(&mut self, classes: &[(&'static str, i64)]) {
        self.string("@");
        self.out.push(NEW);
        self.objects.push(None);
        for (class, version) in classes {
            if self.refer(class) {
                return;
            }
            self.out.push(NEW);
            self.string(class);
            self.int(*version);
            self.objects.push(Some((*class).into()));
        }
        // Based on nothing.
        self.out.push(0x85);
    }

    fn text(&mut self, classes: &[(&'static str, i64)], text: &str) {
        self.begin(classes);
        self.string("+");
        self.int(text.len() as i64);
        self.out.extend(text.as_bytes());
        self.out.push(END);
    }

    fn plain_text(&mut self, text: &str) {
        self.text(&[("NSString", 1), ("NSObject", 0)], text);
    }

    fn number(&mut self, number: i64) {
        let name = Some(number.to_string());
        if self.objects.contains(&name) {
            self.string("@");
            self.refer(&number.to_string());
            return;
        }
        let index = self.objects.len();
        self.begin(&[("NSNumber", 0), ("NSValue", 0), ("NSObject", 0)]);
        self.objects[index] = name;
        // The type of the number, then the number.
        self.string("*");
        if !self.refer("q") {
            self.out.push(NEW);
            self.objects.push(Some("q".into()));
            self.string("q");
        }
        self.string("q");
        self.int(number);
        self.out.push(END);
    }

    /// Refer to a class or type written before, if there is one.
    fn refer(&mut self, name: &str) -> bool {
        let found = self
            .objects
            .iter()
            .position(|known| known.as_deref() == Some(name));
        self.out.extend(found.map(reference));
        found.is_some()
    }

    fn string(&mut self, text: &str) {
        if let Some(index) = self.strings.iter().position(|known| known == text) {
            return self.out.push(reference(index));
        }
        self.strings.push(text.into());
        self.out.push(NEW);
        self.int(text.len() as i64);
        self.out.extend(text.as_bytes());
    }

    fn int(&mut self, number: i64) {
        // The lowest numbers of one byte are taken by the codes above.
        if (-110..=127).contains(&number) {
            self.out.push(number as i8 as u8);
        } else if let Ok(number) = i16::try_from(number) {
            self.out.push(0x81);
            self.out.extend(number.to_le_bytes());
        } else {
            self.out.push(0x82);
            self.out.extend((number as i32).to_le_bytes());
        }
    }
}

fn reference(index: usize) -> u8 {
    FIRST_REFERENCE + u8::try_from(index).expect("few enough classes and types")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::tests::{FIRST, PHOTO_AND_LINK, bytes};

    #[test]
    fn writes_what_apple_writes() {
        assert_eq!(body(&[("lunch at nnon?", &[Mark::Part(0)])]), bytes(FIRST));
        let link = "https://example.com/menu";
        assert_eq!(
            body(&[
                (FILE, &[Mark::File("ATT-PHOTO"), Mark::Part(0)]),
                ("menu: ", &[Mark::Part(1)]),
                (link, &[Mark::Link(link), Mark::Part(1)]),
            ]),
            bytes(PHOTO_AND_LINK)
        );
    }
}
