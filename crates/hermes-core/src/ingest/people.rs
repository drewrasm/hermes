//! Which contact card each handle belongs to (#32).

use std::collections::{BTreeMap, HashMap};

use imessage_database::{
    rusqlite::{self, Transaction, params},
    tables::handle::{Handle, HandleGroups},
};

use crate::contacts::{Book, Card};

/// The card of each handle that has or had one: its id, and whether other cards
/// have the address too.
pub(super) struct Cards(BTreeMap<i32, (i64, bool)>);

impl Cards {
    /// Look up every handle. Without a `book`, or for an address that isn't on
    /// any card now, this is what we found last time.
    pub fn find(
        tx: &Transaction<'_>,
        handles: &[Handle],
        book: Option<&Book>,
    ) -> rusqlite::Result<Self> {
        let mut found: BTreeMap<i32, (i64, bool)> = tx
            .prepare("SELECT handle_id, contact_id, is_shared FROM handle_contact")?
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<Result<_, _>>()?;
        let Some(book) = book else {
            return Ok(Self(found));
        };

        let mut ids: HashMap<String, i64> = tx
            .prepare("SELECT card_key, contact_id FROM contact")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        // Also those we only know by an address they no longer have.
        for card in ids.keys().filter_map(|key| book.card(key)) {
            save(tx, card)?;
        }
        for handle in handles {
            let Some((card, is_shared)) = book.find(&handle.id) else {
                continue;
            };
            let id = match ids.get(&card.key) {
                Some(id) => *id,
                None => {
                    let id = save(tx, card)?;
                    ids.insert(card.key.clone(), id);
                    id
                }
            };
            found.insert(handle.rowid, (id, is_shared));
        }
        Ok(Self(found))
    }

    /// Make handles on one card one person, unless other cards have them too.
    pub fn join(&self, groups: &mut HandleGroups) {
        let mut first: HashMap<i64, i32> = HashMap::new();
        for (handle, (contact, is_shared)) in &self.0 {
            if !is_shared {
                groups.union(*first.entry(*contact).or_insert(*handle), *handle);
            }
        }
    }

    /// Save them, once every handle has its row.
    pub fn save(&self, tx: &Transaction<'_>) -> rusqlite::Result<()> {
        let mut statement = tx.prepare(
            "INSERT INTO handle_contact VALUES (?1, ?2, ?3)
             ON CONFLICT (handle_id) DO UPDATE
                 SET contact_id = excluded.contact_id, is_shared = excluded.is_shared
                 WHERE (contact_id, is_shared) != (excluded.contact_id, excluded.is_shared)",
        )?;
        for (handle, (contact, is_shared)) in &self.0 {
            statement.execute(params![handle, contact, is_shared])?;
        }
        tx.execute(
            "DELETE FROM contact WHERE contact_id NOT IN (SELECT contact_id FROM handle_contact)",
            [],
        )?;
        Ok(())
    }
}

/// Add a card, or update its name. One that lost its name keeps the last one.
fn save(tx: &Transaction<'_>, card: &Card) -> rusqlite::Result<i64> {
    tx.prepare_cached(
        "INSERT INTO contact (card_key, given_name, family_name, organization)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (card_key) DO UPDATE
             SET given_name = iif(?5, excluded.given_name, given_name),
                 family_name = iif(?5, excluded.family_name, family_name),
                 organization = iif(?5, excluded.organization, organization)
         RETURNING contact_id",
    )?
    .query_row(
        params![
            card.key,
            card.given,
            card.family,
            card.organization,
            card.has_name()
        ],
        |r| r.get(0),
    )
}
