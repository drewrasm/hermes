//! A fake Contacts folder.

use std::{fs, path::Path};

use imessage_database::rusqlite::{self, Connection};

use crate::contacts::DATABASE_NAME;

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
