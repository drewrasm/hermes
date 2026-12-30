//! Tests against made-up backups, encrypted the way Apple does it.

use std::{os::unix::fs::PermissionsExt, time::Duration};

use aes_kw::{KeyInit, KwAes256};
use crabapple::backup::crypto::{aes_encrypt_cbc_with_padding, derive_key_from_password};
use imessage_database::{
    plist::{Date, Dictionary, Uid},
    rusqlite::params,
};

use super::*;

pub(crate) const PASSWORD: &str = "correct horse";
const CLASS: u32 = 3;
const CLASS_KEY: [u8; 32] = [7; 32];
const FILE_KEY: [u8; 32] = [9; 32];

/// A backup to write, for one made-up iPhone.
pub(crate) struct Fake {
    pub(crate) folder: PathBuf,
    pub(crate) encrypted: bool,
    /// In seconds since 1970.
    pub(crate) made_at: u64,
    /// ID, domain, path and contents.
    pub(crate) files: Vec<(String, &'static str, String, Vec<u8>)>,
    /// Sizes to put in the index instead of the real ones, by ID.
    recorded: Vec<(&'static str, usize)>,
}

fn dictionary(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let entries = entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value));
    Value::Dictionary(entries.collect::<Dictionary>())
}

fn wrap(key: &[u8; 32], with: &[u8]) -> Vec<u8> {
    let with: [u8; 32] = with.try_into().unwrap();
    let mut wrapped = vec![0; 40];
    KwAes256::new(&with.into())
        .wrap_key(key, &mut wrapped)
        .unwrap();
    wrapped
}

/// A file's own key as Apple stores it: class, then the key wrapped with the
/// class's.
fn file_key() -> Vec<u8> {
    [&CLASS.to_le_bytes()[..], &wrap(&FILE_KEY, &CLASS_KEY)].concat()
}

/// The keys, locked with [`PASSWORD`].
fn key_bag() -> Vec<u8> {
    let key = derive_key_from_password(PASSWORD.as_bytes(), b"salt1", 2, b"salt2", 3).unwrap();
    let number = |n: u32| n.to_be_bytes().to_vec();
    let mut bag = Vec::new();
    for (tag, value) in [
        ("TYPE", number(1)),
        ("UUID", vec![1; 16]),
        ("WRAP", number(0)),
        ("SALT", b"salt2".to_vec()),
        ("ITER", number(3)),
        ("DPIC", number(2)),
        ("DPSL", b"salt1".to_vec()),
        ("UUID", vec![2; 16]),
        ("CLAS", number(CLASS)),
        ("WRAP", number(2)),
        ("WPKY", wrap(&CLASS_KEY, &key)),
    ] {
        bag.extend(tag.as_bytes());
        bag.extend((value.len() as u32).to_be_bytes());
        bag.extend(value);
    }
    bag
}

impl Fake {
    pub(crate) fn new(folder: PathBuf, encrypted: bool) -> Self {
        Self {
            folder,
            encrypted,
            made_at: 1_700_000_000,
            files: Vec::new(),
            recorded: Vec::new(),
        }
    }

    /// Back up a Messages database.
    pub(crate) fn messages(&mut self, contents: Vec<u8>) {
        let path = "Library/SMS/sms.db".to_owned();
        self.files.retain(|(id, ..)| id != MESSAGES_DB);
        self.files
            .push((MESSAGES_DB.into(), "HomeDomain", path, contents));
    }

    /// Back up changes that aren't in the database yet.
    fn changes(&mut self, contents: Vec<u8>) {
        let path = "Library/SMS/sms.db-wal".to_owned();
        self.files.retain(|(id, ..)| id != MESSAGES_WAL);
        self.files
            .push((MESSAGES_WAL.into(), "HomeDomain", path, contents));
    }

    pub(crate) fn attachment(&mut self, path: &str, contents: &[u8]) {
        let id = format!("{:040x}", self.files.len());
        let path = format!("Library/SMS/Attachments/{path}");
        self.files
            .push((id, "MediaDomain", path, contents.to_vec()));
    }

    fn encrypt(&self, contents: &[u8]) -> Vec<u8> {
        match self.encrypted {
            true => aes_encrypt_cbc_with_padding(contents, &FILE_KEY.to_vec().into()).unwrap(),
            false => contents.to_vec(),
        }
    }

    pub(crate) fn path(&self, id: &str) -> PathBuf {
        self.folder.join(&id[..2]).join(id)
    }

    pub(crate) fn status(&self, state: &str) {
        let date = UNIX_EPOCH + Duration::from_secs(self.made_at);
        dictionary([
            ("Date", Value::Date(Date::from(date))),
            ("SnapshotState", state.into()),
        ])
        .to_file_binary(self.folder.join("Status.plist"))
        .unwrap();
    }

    pub(crate) fn write(&self) {
        fs::create_dir_all(&self.folder).unwrap();
        self.status("finished");
        let mut manifest = vec![
            ("IsEncrypted", self.encrypted.into()),
            // From an earlier backup, as we have seen.
            ("Date", Value::Date(Date::from(UNIX_EPOCH))),
            ("Applications", dictionary([])),
            (
                "Lockdown",
                dictionary([
                    ("BuildVersion", "1A1".into()),
                    ("DeviceName", "Test phone".into()),
                    ("ProductType", "iPhone1,1".into()),
                    ("ProductVersion", "27.0".into()),
                    ("SerialNumber", "SERIAL".into()),
                    ("UniqueDeviceID", "DEVICE-1".into()),
                ]),
            ),
        ];
        if self.encrypted {
            manifest.push(("BackupKeyBag", Value::Data(key_bag())));
            manifest.push(("ManifestKey", Value::Data(file_key())));
        }
        dictionary(manifest)
            .to_file_binary(self.folder.join("Manifest.plist"))
            .unwrap();

        let plain = self.folder.with_extension("index");
        let _ = fs::remove_file(&plain);
        let index = Connection::open(&plain).unwrap();
        index
            .execute_batch(
                "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT,
                                     flags INTEGER, file BLOB)",
            )
            .unwrap();
        for (id, domain, path, contents) in &self.files {
            let recorded = self.recorded.iter().find(|(of, _)| of == id);
            let size = recorded.map_or(contents.len(), |(_, size)| *size);
            index
                .execute(
                    "INSERT INTO Files VALUES (?1, ?2, ?3, 1, ?4)",
                    params![id, domain, path, self.metadata(size)],
                )
                .unwrap();
            let to = self.path(id);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(to, self.encrypt(contents)).unwrap();
        }
        index.close().unwrap();
        let index = self.encrypt(&fs::read(&plain).unwrap());
        fs::write(self.folder.join("Manifest.db"), index).unwrap();
        fs::remove_file(plain).unwrap();
    }

    /// What the index says about a file, in Apple's archive format.
    fn metadata(&self, size: usize) -> Vec<u8> {
        let mut file: Vec<(&str, Value)> = [
            "LastModified",
            "Flags",
            "GroupID",
            "LastStatusChange",
            "Birth",
            "Mode",
            "InodeNumber",
        ]
        .map(|key| (key, 1.into()))
        .into();
        file.push(("Size", (size as u64).into()));
        file.push(("ProtectionClass", CLASS.into()));
        if self.encrypted {
            file.push(("EncryptionKey", Value::Uid(Uid::new(2))));
        }
        let objects = vec![
            "$null".into(),
            dictionary(file),
            dictionary([("NS.data", Value::Data(file_key()))]),
        ];
        let mut out = io::Cursor::new(Vec::new());
        dictionary([
            ("$top", dictionary([("root", Value::Uid(Uid::new(1)))])),
            ("$objects", Value::Array(objects)),
        ])
        .to_writer_binary(&mut out)
        .unwrap();
        out.into_inner()
    }

    pub(crate) fn unlock(&self) -> Unlocked {
        unlock(&read(&self.folder).unwrap(), Some(PASSWORD)).unwrap()
    }
}

/// A small database in WAL mode, and changes that are only in its `-wal` file.
fn database(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let path = dir.join("sms.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL; CREATE TABLE message (n); INSERT INTO message VALUES (1);
         PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0;
         INSERT INTO message VALUES (2);",
    )
    .unwrap();
    let wal = fs::read(dir.join("sms.db-wal")).unwrap();
    (fs::read(path).unwrap(), wal)
}

#[test]
fn takes_the_messages_out_and_cleans_up() {
    for encrypted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (db, wal) = database(dir.path());
        let mut fake = Fake::new(dir.path().join("backup"), encrypted);
        fake.messages(db);
        fake.changes(wal);
        fake.write();
        let index = fs::read(fake.folder.join("Manifest.db")).unwrap();

        let work = dir.path().join("work");
        let mut last = (0, 0);
        let contents = fake
            .unlock()
            .open(&work, |done, total| last = (done, total))
            .unwrap();
        assert!(last.0 > 0 && last.0 == last.1, "{last:?}");
        let count: i64 = Connection::open(contents.database())
            .unwrap()
            .query_row("SELECT count(*) FROM message", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2, "encrypted: {encrypted}");

        assert_eq!(contents.remove(), None);
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        // The backup is as it was, with nothing next to its index.
        assert_eq!(fs::read(fake.folder.join("Manifest.db")).unwrap(), index);
        assert!(!fake.folder.join("Manifest.db-journal").exists());
    }
}

#[test]
fn says_what_is_wrong_with_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(dir.path().join("backup"), true);
    fake.messages(database(dir.path()).0);
    fake.write();
    let info = read(&fake.folder).unwrap();
    assert!(info.encrypted);
    assert!(matches!(
        unlock(&info, Some("nope")),
        Err(BackupError::WrongPassword)
    ));
    assert!(matches!(
        unlock(&info, None),
        Err(BackupError::PasswordNeeded)
    ));
}

#[test]
fn finds_the_newest_backup_of_each_device() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Backup");
    assert_eq!(find(&root).unwrap(), Found::default());

    let mut old = Fake::new(root.join("old"), true);
    old.write();
    old.made_at += 60;
    old.folder = root.join("new");
    old.write();
    old.made_at += 60;
    old.folder = root.join("being-made");
    old.write();
    old.status("uploading");
    fs::write(root.join(".DS_Store"), "").unwrap();
    fs::create_dir(root.join("empty")).unwrap();

    let found = find(&root).unwrap();
    let folders: Vec<_> = found.newest.iter().map(|b| b.folder.clone()).collect();
    assert_eq!(folders, [root.join("new")]);
    // Not the date in `Manifest.plist`.
    assert_eq!(found.newest[0].made_at_ms, 1_700_000_060_000);
    assert_eq!(
        found.skipped,
        [("the backup isn't finished".to_owned(), 1)].into()
    );
}

#[test]
fn refuses_a_backup_that_was_replaced_or_has_no_messages() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let mut fake = Fake::new(dir.path().join("backup"), true);
    fake.write();
    let result = fake.unlock().open(&work, |_, _| {});
    assert!(matches!(
        result,
        Err(IngestError::Backup(BackupError::NoMessages))
    ));

    fake.messages(database(dir.path()).0);
    fake.write();
    let unlocked = fake.unlock();
    fake.made_at += 1;
    fake.status("finished");
    let result = unlocked.open(&work, |_, _| {});
    assert!(matches!(
        result,
        Err(IngestError::Backup(BackupError::Changed))
    ));
    assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
}

#[test]
fn a_backup_must_say_it_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(dir.path().join("backup"), true);
    fake.write();
    let status = fake.folder.join("Status.plist");
    dictionary([("Date", Value::Date(Date::from(UNIX_EPOCH)))])
        .to_file_binary(&status)
        .unwrap();
    assert!(matches!(read(&fake.folder), Err(BackupError::Unfinished)));
    fs::write(&status, "damaged").unwrap();
    assert!(matches!(
        read(&fake.folder),
        Err(BackupError::Unreadable(_))
    ));
    fs::remove_file(&status).unwrap();
    assert!(matches!(
        read(&fake.folder),
        Err(BackupError::Unreadable(_))
    ));
}

#[test]
fn a_decrypted_copy_that_stays_behind_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(dir.path().join("backup"), true);
    fake.messages(database(dir.path()).0);
    fake.write();
    let work = dir.path().join("work");
    let lock = |mode| {
        for entry in fs::read_dir(&work).unwrap() {
            let private = fs::Permissions::from_mode(mode);
            fs::set_permissions(entry.unwrap().path(), private).unwrap();
        }
    };
    let result = fake.unlock().open(&work, |_, _| {
        // A new backup starts, and nothing in our folder can be deleted.
        fake.status("new");
        lock(0o500);
    });
    lock(0o700);
    let Err(IngestError::AfterSnapshot { path, .. }) = result else {
        panic!("not reported");
    };
    assert!(path.unwrap().starts_with(work.canonicalize().unwrap()));
}

#[test]
fn an_index_cannot_lead_out_of_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    fs::write(&outside, "secret").unwrap();
    let mut fake = Fake::new(dir.path().join("backup"), false);
    fake.messages(database(dir.path()).0);
    fake.write();
    let index = Connection::open(fake.folder.join("Manifest.db")).unwrap();
    for (id, name) in [(outside.to_str().unwrap(), "a"), ("../../outside", "b")] {
        index
            .execute(
                "INSERT INTO Files VALUES (?1, 'MediaDomain', ?2, 1, ?3)",
                params![id, format!("Library/SMS/{name}"), fake.metadata(6)],
            )
            .unwrap();
    }
    index.close().unwrap();
    let contents = fake
        .unlock()
        .open(&dir.path().join("work"), |_, _| {})
        .unwrap();
    for name in ["a", "b"] {
        let found = contents.attachment(&format!("~/Library/SMS/{name}"));
        assert!(found.unwrap().is_none());
    }
}

#[test]
fn finds_attachments_by_either_kind_of_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(dir.path().join("backup"), true);
    fake.messages(database(dir.path()).0);
    fake.attachment("a/photo.heic", b"photo");
    fake.write();
    let contents = fake
        .unlock()
        .open(&dir.path().join("work"), |_, _| {})
        .unwrap();
    for path in [
        "~/Library/SMS/Attachments/a/photo.heic",
        "/var/mobile/Library/SMS/Attachments/a/photo.heic",
    ] {
        let entry = contents.attachment(path).unwrap().expect(path);
        let mut read = Vec::new();
        contents
            .reader(&entry)
            .unwrap()
            .read_to_end(&mut read)
            .unwrap();
        assert_eq!(read, b"photo");
    }
    // Decrypts fine, but isn't the file in the index.
    let entry = contents.attachment("~/Library/SMS/Attachments/a/photo.heic");
    let entry = entry.unwrap().unwrap();
    fs::write(fake.path(&entry.file_id), fake.encrypt(b"other photo")).unwrap();
    let result = contents
        .reader(&entry)
        .unwrap()
        .read_to_end(&mut Vec::new());
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);

    for path in ["~/Library/SMS/Attachments/a/other.heic", "photo.heic", "~/"] {
        assert!(contents.attachment(path).unwrap().is_none(), "{path}");
    }
}

#[test]
fn a_file_must_be_as_long_as_the_index_says() {
    let read = |size, left| {
        let from = io::repeat(1).take(size);
        Exactly { from, left }.read_to_end(&mut Vec::new())
    };
    assert_eq!(read(100, 100).unwrap(), 100);
    for wrong in [99, 101] {
        let err = read(100, wrong).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}

/// Open a backup, and return the number of messages or the error.
fn count_messages(fake: &Fake, work: &Path) -> Result<i64, String> {
    fake.write();
    let mut last = (0, 0);
    let contents = fake
        .unlock()
        .open(work, |done, total| {
            assert!(done <= total, "{done} of {total}");
            last = (done, total);
        })
        .map_err(|err| err.to_string());
    let count = contents.map(|contents| {
        assert_eq!(last.0, last.1);
        Connection::open(contents.database())
            .unwrap()
            .query_row("SELECT count(*) FROM message", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(fs::read_dir(work).unwrap().count(), 0);
    count
}

#[test]
fn a_whole_database_can_have_another_size_in_the_index() {
    for encrypted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let (db, _) = database(dir.path());
        let size = db.len();
        let mut fake = Fake::new(dir.path().join("backup"), encrypted);
        for recorded in [size + 144 * 4096, size - 4096, 0] {
            fake.messages(db.clone());
            fake.recorded = vec![(MESSAGES_DB, recorded)];
            assert_eq!(count_messages(&fake, &work), Ok(1), "{recorded}");
        }

        let mut old_header = db.clone();
        old_header[95] ^= 1;
        let mut not_a_database = db.clone();
        not_a_database[0] = 0;
        for (what, wrong) in [
            ("cut off", db[..size - 4096].to_vec()),
            ("cut off in a page", db[..size - 1].to_vec()),
            ("cut off in the header", db[..50].to_vec()),
            ("too long", [&db[..], &[0; 4096]].concat()),
            ("page count not current", old_header),
            ("another kind of file", not_a_database),
        ] {
            let found = wrong.len();
            fake.messages(wrong);
            fake.recorded = vec![(MESSAGES_DB, size + 8192)];
            let sizes = format!("{found} bytes, but the backup says {}", size + 8192);
            let err = count_messages(&fake, &work).unwrap_err();
            assert!(
                err.contains(DB_NAME) && err.contains(&sizes),
                "{what}: {err}"
            );
        }

        // As long as its header says, but damaged further on.
        let mut damaged = db.clone();
        damaged[4096..].fill(0xff);
        fake.messages(damaged);
        let err = count_messages(&fake, &work).unwrap_err();
        assert!(err.contains("could not copy"), "{err}");
    }
}

#[test]
fn recent_changes_are_never_lost_silently() {
    for encrypted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let (db, wal) = database(dir.path());
        let (db_size, wal_size) = (db.len(), wal.len());
        let mut fake = Fake::new(dir.path().join("backup"), encrypted);
        fake.messages(db);
        fake.changes(wal);
        assert_eq!(count_messages(&fake, &work), Ok(2));

        for recorded in [wal_size - 1, wal_size + 1] {
            fake.recorded = vec![(MESSAGES_WAL, recorded)];
            let sizes = format!("{wal_size} bytes, but the backup says {recorded}");
            let err = count_messages(&fake, &work).unwrap_err();
            assert!(err.contains(WAL_NAME) && err.contains(&sizes), "{err}");
        }
        fake.recorded = vec![(MESSAGES_WAL, 0)];
        let err = count_messages(&fake, &work).unwrap_err();
        assert!(err.contains("says it is empty"), "{err}");
        // The database is whole, but the changes may not belong to it.
        fake.recorded = vec![(MESSAGES_DB, db_size + 4096)];
        let err = count_messages(&fake, &work).unwrap_err();
        assert!(err.contains("may not belong to it"), "{err}");

        fake.changes(Vec::new());
        assert_eq!(count_messages(&fake, &work), Ok(1));
        fake.recorded.clear();
        assert_eq!(count_messages(&fake, &work), Ok(1));
        // Nothing to lose if an empty file isn't there at all.
        fs::remove_file(fake.path(MESSAGES_WAL)).unwrap();
        assert!(fake.unlock().open(&work, |_, _| {}).is_ok());
    }
}

#[test]
fn an_endless_file_cannot_fill_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let (db, wal) = database(dir.path());
    let mut fake = Fake::new(dir.path().join("backup"), false);
    fake.messages(db);
    fake.changes(wal);
    let index = fake.folder.join("Manifest.db");
    for path in [fake.path(MESSAGES_DB), fake.path(MESSAGES_WAL), index] {
        fake.write();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
        let err = fake.unlock().open(&work, |_, _| {}).err().unwrap();
        assert!(err.to_string().contains("ordinary file"), "{err}");
        fs::remove_file(&path).unwrap();
    }

    // One that grows after we looked.
    fake.write();
    let contents = fake.unlock().open(&work, |_, _| {}).unwrap();
    let entry = contents.backup.get_file(MESSAGES_DB).unwrap();
    let to = dir.path().join("copy");
    let file = create(&to).unwrap();
    let stored = contents.stored_size(&entry).unwrap();
    let copy = |stored| contents.copy(&entry, DB_NAME, stored, &file, &to, &mut |_| {});
    assert_eq!(copy(stored).unwrap(), stored);
    let err = copy(stored - 1).unwrap_err();
    assert!(err.to_string().contains("grew"), "{err}");
}
