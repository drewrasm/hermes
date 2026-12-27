//! The Mac's Contacts: whose phone number or email is this? (#32)
//!
//! Only reads. How to find and match cards is adapted from `contacts.rs` in
//! `imessage-exporter` by ReagentX (GPL-3.0), which isn't part of the library.

use std::{
    collections::HashMap,
    env, fmt, fs, io,
    path::{Path, PathBuf},
};

use imessage_database::rusqlite::{self, Connection, OpenFlags};

const DATABASE_NAME: &str = "AddressBook-v22.abcddb";

/// Shorter numbers would match by accident.
const MIN_PHONE_DIGITS: usize = 7;

/// What Contacts calls a person in its database, and the number that has stood
/// for it so far.
const CARD_TYPES: [(&str, i64); 2] = [("ABCDContact", 22), ("ABCDSubscribedContact", 23)];

/// Why Contacts could not be read. Names we already have are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactsProblem {
    Missing,
    Denied,
    /// Damaged, in use, or in a format we don't know.
    Unreadable,
}

impl fmt::Display for ContactsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "there is no Contacts database",
            Self::Denied => "access denied",
            Self::Unreadable => "the Contacts database is damaged, busy or in an unknown format",
        })
    }
}

impl From<rusqlite::Error> for ContactsProblem {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unreadable
    }
}

impl From<io::Error> for ContactsProblem {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::Missing,
            io::ErrorKind::PermissionDenied => Self::Denied,
            _ => Self::Unreadable,
        }
    }
}

/// Where this user's Contacts are.
pub fn default_folder() -> Option<PathBuf> {
    Some(env::home_dir()?.join("Library/Application Support/AddressBook"))
}

/// One contact card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Card {
    /// Contacts' own id, the same each time we look.
    pub key: String,
    pub given: Option<String>,
    pub family: Option<String>,
    pub organization: Option<String>,
}

impl Card {
    /// How much of a name it has.
    fn score(&self) -> u8 {
        2 * u8::from(self.given.is_some())
            + 2 * u8::from(self.family.is_some())
            + u8::from(self.organization.is_some())
    }

    pub fn has_name(&self) -> bool {
        self.score() > 0
    }
}

/// Every card, by address.
#[derive(Debug, Default)]
pub(crate) struct Book {
    cards: Vec<Card>,
    by_key: HashMap<String, usize>,
    by_address: HashMap<String, Vec<usize>>,
}

impl Book {
    /// Read all accounts in a folder like [`default_folder`]. All or nothing:
    /// with a part missing, a shared address would look like it has one owner.
    pub fn read(folder: &Path) -> Result<Self, ContactsProblem> {
        let mut book = Self::default();
        let mut found = false;
        let mut databases = vec![folder.join(DATABASE_NAME)];
        match fs::read_dir(folder.join("Sources")) {
            Ok(accounts) => {
                for account in accounts {
                    databases.push(account?.path().join(DATABASE_NAME));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        // So that the first of two equal names is the same each time.
        databases[1..].sort();
        for path in databases {
            // SQLite wouldn't say why it can't open one.
            match fs::File::open(&path).map_err(ContactsProblem::from) {
                Ok(_) => {}
                Err(ContactsProblem::Missing) => continue,
                Err(problem) => return Err(problem),
            }
            let db = Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(std::time::Duration::from_secs(5))?;
            book.add(&db)?;
            found = true;
        }
        if found {
            Ok(book)
        } else {
            Err(ContactsProblem::Missing)
        }
    }

    fn add(&mut self, db: &Connection) -> rusqlite::Result<()> {
        let db = db.unchecked_transaction()?;
        let types = CARD_TYPES.map(|(name, usual)| {
            db.query_row(
                "SELECT Z_ENT FROM Z_PRIMARYKEY WHERE Z_NAME = ?1",
                [name],
                |r| r.get(0),
            )
            .unwrap_or(usual)
        });
        // The user's own card says nothing about who they talk to.
        let mut statement = db.prepare(
            "SELECT Z_PK, ZUNIQUEID, ZFIRSTNAME, ZLASTNAME, ZORGANIZATION FROM ZABCDRECORD
             WHERE Z_ENT IN (?1, ?2) AND ZCONTAINERWHERECONTACTISME IS NULL
               AND ZUNIQUEID IS NOT NULL
             ORDER BY Z_PK",
        )?;
        let mut rows = statement.query(types)?;
        let mut in_this_file: HashMap<i64, usize> = HashMap::new();
        while let Some(row) = rows.next()? {
            let name = |column| -> rusqlite::Result<Option<String>> {
                let name: Option<String> = row.get(column)?;
                Ok(name
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty()))
            };
            let card = Card {
                key: row.get(1)?,
                given: name(2)?,
                family: name(3)?,
                organization: name(4)?,
            };
            let index = *self.by_key.entry(card.key.clone()).or_insert_with(|| {
                self.cards.push(card);
                self.cards.len() - 1
            });
            in_this_file.insert(row.get(0)?, index);
        }

        for (sql, keys) in [
            (
                "SELECT ZOWNER, ZFULLNUMBER FROM ZABCDPHONENUMBER
                 WHERE ZOWNER IS NOT NULL AND ZFULLNUMBER IS NOT NULL",
                phone_keys as fn(&str) -> Vec<String>,
            ),
            (
                "SELECT ZOWNER, ZADDRESSNORMALIZED FROM ZABCDEMAILADDRESS
                 WHERE ZOWNER IS NOT NULL AND ZADDRESSNORMALIZED IS NOT NULL",
                email_keys,
            ),
        ] {
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let Some(card) = in_this_file.get(&row.get(0)?) else {
                    continue;
                };
                for key in keys(&row.get::<_, String>(1)?) {
                    let owners = self.by_address.entry(key).or_default();
                    if !owners.contains(card) {
                        owners.push(*card);
                    }
                }
            }
        }
        Ok(())
    }

    /// The card with this address, and whether others have it too. Of several,
    /// the one with the fullest name.
    pub fn find(&self, address: &str) -> Option<(&Card, bool)> {
        let keys = if address.contains('@') {
            email_keys(address)
        } else {
            phone_keys(address)
        };
        let mut owners: Vec<usize> = Vec::new();
        for owner in keys
            .iter()
            .filter_map(|key| self.by_address.get(key))
            .flatten()
        {
            if !owners.contains(owner) {
                owners.push(*owner);
            }
        }
        let best = owners
            .iter()
            .map(|owner| &self.cards[*owner])
            .reduce(|best, card| {
                if card.score() > best.score() {
                    card
                } else {
                    best
                }
            })?;
        Some((best, owners.len() > 1))
    }

    pub fn card(&self, key: &str) -> Option<&Card> {
        self.by_key.get(key).map(|index| &self.cards[*index])
    }
}

/// Some cards have several addresses in one field, or `<` and `>` around one.
fn email_keys(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|email| email.trim_matches(['<', '>']).to_lowercase())
        .filter(|email| !email.is_empty())
        .collect()
}

/// The ways a number may be written, on a card or by Messages. One with a `+`
/// has its country code. One without may too, unless it has the length of an
/// American number, which is often saved without its 1. Reading that as another
/// country's could mix up two people.
fn phone_keys(text: &str) -> Vec<String> {
    let text = text.trim();
    // Businesses have an address like `urn:biz:...`.
    if text.contains("urn:") {
        return vec![];
    }
    let mut digits = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else if digits.len() >= MIN_PHONE_DIGITS && (c.is_alphabetic() || ",;#".contains(c)) {
            // An extension, like `x12` or `,12`.
            break;
        }
    }
    if digits.len() < MIN_PHONE_DIGITS {
        return vec![];
    }
    let has_code = text.starts_with('+');
    if !has_code && digits.len() == 10 {
        return vec![format!("+1{digits}"), digits];
    }
    let mut keys = vec![format!("+{digits}")];
    if digits.len() == 11 && digits.starts_with('1') {
        keys.push(digits[1..].to_owned());
    }
    if !has_code {
        keys.push(digits);
    }
    keys
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A made-up Contacts folder. Each account is a list of cards: id, first
    /// name, last name, company, and addresses.
    pub(crate) type FakeCard<'a> = (&'a str, &'a str, &'a str, &'a str, &'a [&'a str]);

    pub(crate) fn write(folder: &Path, accounts: &[&[FakeCard<'_>]]) {
        let _ = fs::remove_dir_all(folder);
        for (number, cards) in accounts.iter().enumerate() {
            let account = folder.join("Sources").join(number.to_string());
            fs::create_dir_all(&account).unwrap();
            let db = Connection::open(account.join(DATABASE_NAME)).unwrap();
            db.execute_batch(
                "CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER, Z_NAME TEXT);
                 INSERT INTO Z_PRIMARYKEY VALUES (30, 'ABCDContact'), (22, 'ABCDGroup');
                 CREATE TABLE ZABCDRECORD (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER,
                     ZUNIQUEID TEXT, ZFIRSTNAME TEXT, ZLASTNAME TEXT, ZORGANIZATION TEXT,
                     ZCONTAINERWHERECONTACTISME INTEGER);
                 CREATE TABLE ZABCDPHONENUMBER (ZOWNER INTEGER, ZFULLNUMBER TEXT);
                 CREATE TABLE ZABCDEMAILADDRESS (ZOWNER INTEGER, ZADDRESSNORMALIZED TEXT);",
            )
            .unwrap();
            for (id, first, last, company, addresses) in *cards {
                db.execute(
                    "INSERT INTO ZABCDRECORD (Z_ENT, ZUNIQUEID, ZFIRSTNAME, ZLASTNAME,
                                              ZORGANIZATION)
                     VALUES (30, ?1, ?2, nullif(?3, ''), nullif(?4, ''))",
                    [id, first, last, company],
                )
                .unwrap();
                let owner = db.last_insert_rowid();
                for address in *addresses {
                    let table = if address.contains('@') {
                        "ZABCDEMAILADDRESS"
                    } else {
                        "ZABCDPHONENUMBER"
                    };
                    db.execute(
                        &format!("INSERT INTO {table} VALUES (?1, ?2)"),
                        rusqlite::params![owner, address],
                    )
                    .unwrap();
                }
            }
        }
    }

    fn book(accounts: &[&[FakeCard<'_>]]) -> Book {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), accounts);
        Book::read(dir.path()).unwrap()
    }

    fn found(book: &Book, address: &str) -> Option<(String, bool)> {
        book.find(address)
            .map(|(card, shared)| (card.key.clone(), shared))
    }

    #[test]
    fn numbers_match_however_they_are_written() {
        let book = book(&[&[
            ("plus", "Sam", "", "", &["+1 (555) 010-0100"]),
            ("bare", "Kim", "", "", &["(555) 010-0200"]),
            ("uk", "Ada", "", "", &["+44 7700 900123"]),
            ("mail", "Lee", "", "", &["<Lee@Example.com>"]),
            ("code", "Max", "", "", &["1 555 010 0300", "44 7700 900456"]),
            ("ext", "Joy", "", "", &["(555) 010-0400 x12"]),
            ("pause", "Roy", "", "", &["+1 555 010 0500,,34#"]),
            ("austria", "Eva", "", "", &["(435) 010-0600"]),
        ]]);
        let is = |address: &str, key: &str| {
            assert_eq!(
                found(&book, address),
                Some((key.into(), false)),
                "{address}"
            );
        };
        is("+15550100100", "plus");
        is("5550100100", "plus");
        is("+15550100200", "bare");
        is("+447700900123", "uk");
        is("lee@example.com", "mail");
        is("+15550100300", "code");
        is("5550100300", "code");
        is("+447700900456", "code");
        is("+15550100400", "ext");
        is("+15550100500", "pause");
        is("+14350100600", "austria");
        for other in [
            "+5550100100",
            "+5550100200",
            "+4350100600",
            "+17700900123",
            "100",
            "urn:biz:5550100100",
            "",
            "a@b.c",
        ] {
            assert_eq!(found(&book, other), None, "{other}");
        }
    }

    #[test]
    fn an_address_on_two_cards_is_shared() {
        // The same number, once with and once without its country code.
        let book = book(&[
            &[("a", "Sam", "", "", &["+15550100100", "sam@example.com"])],
            &[("b", "Kim", "Lee", "", &["555-010-0100"])],
        ]);
        assert_eq!(found(&book, "+15550100100"), Some(("b".into(), true)));
        assert_eq!(found(&book, "sam@example.com"), Some(("a".into(), false)));
    }

    #[test]
    fn the_same_card_in_two_accounts_is_one() {
        let card: FakeCard<'_> = ("a", "Sam", "", "", &["+15550100100"]);
        let book = book(&[&[card], &[card]]);
        assert_eq!(found(&book, "+15550100100"), Some(("a".into(), false)));
    }

    #[test]
    fn the_users_own_card_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &[&[("me", "Me", "", "", &["+15550100100"])]]);
        Connection::open(dir.path().join("Sources/0").join(DATABASE_NAME))
            .unwrap()
            .execute("UPDATE ZABCDRECORD SET ZCONTAINERWHERECONTACTISME = 1", [])
            .unwrap();
        let book = Book::read(dir.path()).unwrap();
        assert_eq!(found(&book, "+15550100100"), None);
    }

    #[test]
    fn trouble_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let read = || Book::read(dir.path()).err();
        assert_eq!(read(), Some(ContactsProblem::Missing));
        write(dir.path(), &[&[("a", "Sam", "", "", &[])], &[]]);
        assert_eq!(read(), None);
        // One unreadable account is enough.
        fs::write(dir.path().join("Sources/1").join(DATABASE_NAME), "nonsense").unwrap();
        assert_eq!(read(), Some(ContactsProblem::Unreadable));
    }
}
