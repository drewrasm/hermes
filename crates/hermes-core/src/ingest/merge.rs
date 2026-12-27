//! Which handles are one person, and which chats are one conversation.
//!
//! The crate decides the groups, over our rows rather than the snapshot, which
//! may already have dropped some. Its group ids change between runs, so we keep
//! our own. Rules: `docs/schema.md` > People and conversations.

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};

use imessage_database::{
    rusqlite::{self, Transaction, params},
    tables::{
        chat::Chat,
        chat_handle::ChatToHandle,
        handle::{Handle, HandleGroups},
    },
};

use super::people::Cards;
use crate::contacts::Book;

/// The crate uses 32-bit ids, like Apple's.
fn small(id: i64) -> rusqlite::Result<i32> {
    i32::try_from(id).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, id))
}

/// What a group of members should be stored as.
#[derive(Debug, PartialEq, Eq)]
struct Assignment {
    /// The id to use, or `None` for a new one.
    id: Option<i64>,
    /// Ids that are now part of it.
    absorbed: Vec<i64>,
}

/// Match new groups to the ids their members already have. The oldest id
/// survives a merge; in a split, the part with the oldest member keeps the id.
fn assign(groups: &[BTreeSet<i64>], current: &BTreeMap<i64, i64>) -> Vec<Assignment> {
    // `current` is ordered by member, so the first group to claim an id is the
    // one that has its oldest member.
    let group_of: HashMap<i64, usize> = groups
        .iter()
        .enumerate()
        .flat_map(|(index, members)| members.iter().map(move |member| (*member, index)))
        .collect();
    let mut owner: BTreeMap<i64, usize> = BTreeMap::new();
    for (member, id) in current {
        if let Some(group) = group_of.get(member) {
            owner.entry(*id).or_insert(*group);
        }
    }
    let mut assigned: Vec<Assignment> = groups
        .iter()
        .map(|_| Assignment {
            id: None,
            absorbed: vec![],
        })
        .collect();
    for (id, group) in owner {
        let assignment = &mut assigned[group];
        match assignment.id {
            None => assignment.id = Some(id),
            Some(_) => assignment.absorbed.push(id),
        }
    }
    assigned
}

/// Turn the crate's `member -> label` map into groups, oldest member first.
fn groups_from(labels: impl IntoIterator<Item = (i32, i32)>) -> Vec<BTreeSet<i64>> {
    let mut by_label: HashMap<i32, BTreeSet<i64>> = HashMap::new();
    for (member, label) in labels {
        by_label.entry(label).or_default().insert(member.into());
    }
    let mut groups: Vec<_> = by_label.into_values().collect();
    groups.sort_by_key(|members| members.first().copied());
    groups
}

/// A handle from the source.
pub(super) struct NewHandle {
    pub address: String,
    pub service: String,
    pub person: Option<String>,
}

/// Save handles we don't have, and regroup them all into people. Returns our id
/// for each of `found`, in order.
///
/// An older snapshot (`fill_only`) can't change a person id we already have. No
/// id means Apple hasn't worked out who it is, so it never clears one. Contacts
/// are as they are now, however old the snapshot is.
pub(super) fn save_handles(
    tx: &Transaction<'_>,
    run_id: i64,
    found: &[NewHandle],
    fill_only: bool,
    book: Option<&Book>,
) -> rusqlite::Result<Vec<i64>> {
    let mut known: HashMap<(String, String), i64> = HashMap::new();
    let mut people: BTreeMap<i64, i64> = BTreeMap::new();
    let mut rows: Vec<Handle> = Vec::new();
    let mut statement = tx.prepare(
        "SELECT handle_id, address, service, person_centric_id, participant_id
         FROM handle ORDER BY handle_id",
    )?;
    let mut stored = statement.query([])?;
    while let Some(row) = stored.next()? {
        let (id, address): (i64, String) = (row.get(0)?, row.get(1)?);
        rows.push(Handle {
            rowid: small(id)?,
            id: address.clone(),
            person_centric_id: row.get(3)?,
        });
        known.insert((address, row.get(2)?), id);
        people.insert(id, row.get(4)?);
    }

    let mut ids = Vec::with_capacity(found.len());
    let mut new = Vec::new();
    let mut next = people.keys().next_back().copied().unwrap_or(0) + 1;
    for handle in found {
        let person = handle.person.as_ref().filter(|person| !person.is_empty());
        let id = *known
            .entry((handle.address.clone(), handle.service.clone()))
            .or_insert_with(|| {
                new.push((next, handle));
                next += 1;
                next - 1
            });
        // Ids have no gaps: handles are never deleted.
        match rows.get_mut((id - 1) as usize) {
            Some(row) => {
                if let Some(person) = person
                    && (row.person_centric_id.is_none() || !fill_only)
                {
                    row.person_centric_id = Some(person.clone());
                }
            }
            None => rows.push(Handle {
                rowid: small(id)?,
                id: handle.address.clone(),
                person_centric_id: person.cloned(),
            }),
        }
        ids.push(id);
    }

    let new: HashMap<i64, &NewHandle> = new.into_iter().collect();
    let cards = Cards::find(tx, &rows, book)?;
    let mut handle_groups = HandleGroups::from_rows(&rows);
    cards.join(&mut handle_groups);
    let labels = handle_groups.finalize();
    // Row 0 is the crate's stand-in for the user, who isn't a handle here.
    let groups = groups_from(labels.into_iter().filter(|(member, _)| *member != 0));
    for (members, assignment) in groups.iter().zip(assign(&groups, &people)) {
        let participant = match assignment.id {
            Some(id) => id,
            None => {
                tx.prepare_cached("INSERT INTO participant (created_run_id) VALUES (?1)")?
                    .execute([run_id])?;
                tx.last_insert_rowid()
            }
        };
        for absorbed in assignment.absorbed {
            tx.prepare_cached(
                "UPDATE participant SET merged_into = ?1
                 WHERE participant_id = ?2 OR merged_into = ?2",
            )?
            .execute([participant, absorbed])?;
        }
        for member in members {
            let person = &rows[(*member - 1) as usize].person_centric_id;
            match new.get(member) {
                Some(handle) => tx
                    .prepare_cached("INSERT INTO handle VALUES (?1, ?2, ?3, ?4, ?5)")?
                    .execute(params![
                        member,
                        handle.address,
                        handle.service,
                        person,
                        participant
                    ])?,
                None => tx
                    .prepare_cached(
                        "UPDATE handle SET person_centric_id = ?2, participant_id = ?3
                         WHERE handle_id = ?1
                           AND (person_centric_id IS NOT ?2 OR participant_id != ?3)",
                    )?
                    .execute(params![member, person, participant])?,
            };
        }
    }
    cards.save(tx)?;
    Ok(ids)
}

/// Give each chat one entry pointing at one canonical chat per linked set, which
/// is what [`ChatToHandle::dedupe`] takes. Our links pile up over many runs, so
/// a chat can be in several pairs.
fn canonical_chats(links: &[(i32, i32)]) -> HashMap<i32, i32> {
    let mut neighbors: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    for (a, b) in links {
        neighbors.entry(*a).or_default().push(*b);
        neighbors.entry(*b).or_default().push(*a);
    }
    let mut canonical = HashMap::new();
    for start in neighbors.keys() {
        let mut queue = vec![*start];
        while let Some(chat) = queue.pop() {
            if let Entry::Vacant(entry) = canonical.entry(chat) {
                entry.insert(*start);
                queue.extend(&neighbors[&chat]);
            }
        }
    }
    canonical
}

/// Regroup every chat into conversations and refresh their totals.
pub(super) fn save_conversations(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let mut chats: HashMap<i32, Chat> = HashMap::new();
    let mut current: BTreeMap<i64, i64> = BTreeMap::new();
    let mut is_group: HashMap<i32, bool> = HashMap::new();
    let mut statement = tx.prepare(
        "SELECT chat_id, chat_identifier, service, display_name, filter_status, conversation_id,
                instr(guid, ';+;') > 0
         FROM chat",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let rowid = small(id)?;
        chats.insert(
            rowid,
            Chat {
                rowid,
                chat_identifier: row.get(1)?,
                service_name: row.get(2)?,
                display_name: row.get(3)?,
                is_filtered: row.get(4)?,
                is_blackholed: None,
                is_pending_review: None,
            },
        );
        if let Some(conversation) = row.get(5)? {
            current.insert(id, conversation);
        }
        is_group.insert(rowid, row.get(6)?);
    }

    // Who is in it now; for one Apple has emptied, who used to be.
    let members: HashMap<i32, BTreeSet<i32>> = pairs(
        tx,
        "SELECT chat_id, handle_id FROM chat_participant p
         WHERE is_current = 1 OR NOT EXISTS (
             SELECT 1 FROM chat_participant c WHERE c.chat_id = p.chat_id AND c.is_current = 1)",
    )?
    .into_iter()
    .fold(HashMap::new(), |mut all, (chat, handle)| {
        all.entry(chat).or_insert_with(BTreeSet::new).insert(handle);
        all
    });
    let people: HashMap<i32, i32> = pairs(tx, "SELECT handle_id, participant_id FROM handle")?
        .into_iter()
        .collect();
    let mut links = pairs(tx, "SELECT chat_id, linked_chat_id FROM chat_link")?;
    links.extend(chats_sharing_messages(tx)?);
    let links = canonical_chats(&links);

    let mut labels = ChatToHandle::dedupe(&members, &links, &people, &chats);
    // Chats with neither members nor links get no label. Each stands alone.
    let next = labels.values().max().map_or(0, |label| label + 1);
    let mut unlabeled: Vec<i32> = chats
        .keys()
        .filter(|chat| !labels.contains_key(chat))
        .copied()
        .collect();
    unlabeled.sort_unstable();
    labels.extend(unlabeled.into_iter().zip(next..).collect::<Vec<_>>());

    let mut activity: HashMap<i32, i64> = HashMap::new();
    let mut statement = tx.prepare(
        "SELECT chat_id, MAX(sent_at_ms) FROM message WHERE chat_id IS NOT NULL GROUP BY chat_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        activity.insert(small(row.get(0)?)?, row.get(1)?);
    }
    let representatives = ChatToHandle::representatives(&labels, &chats, &activity, &members);

    let groups = groups_from(labels);
    let mut assigned = Vec::with_capacity(groups.len());
    for (chat_ids, assignment) in groups.iter().zip(assign(&groups, &current)) {
        let conversation = match assignment.id {
            Some(id) => id,
            None => {
                tx.prepare_cached("INSERT INTO conversation DEFAULT VALUES")?
                    .execute([])?;
                tx.last_insert_rowid()
            }
        };
        for absorbed in assignment.absorbed {
            tx.prepare_cached(
                "UPDATE conversation
                 SET merged_into = ?1, representative_chat_id = NULL, message_count = 0,
                     last_message_at_ms = NULL
                 WHERE conversation_id = ?2 OR merged_into = ?2",
            )?
            .execute([conversation, absorbed])?;
        }
        for chat in chat_ids {
            tx.prepare_cached(
                "UPDATE chat SET conversation_id = ?2
                 WHERE chat_id = ?1 AND conversation_id IS NOT ?2",
            )?
            .execute([*chat, conversation])?;
        }
        assigned.push((conversation, chat_ids));
    }
    // The totals need every chat to be in its final place.
    for (conversation, chat_ids) in assigned {
        let Some(first) = chat_ids.first() else {
            continue;
        };
        let representative = representatives[&small(*first)?];
        let several_people = members.get(&representative).is_some_and(|handles| {
            let distinct: BTreeSet<_> = handles.iter().map(|handle| people.get(handle)).collect();
            distinct.len() > 1
        });
        tx.prepare_cached(
            "UPDATE conversation
             SET representative_chat_id = ?2, display_name = ?3, is_group = ?4,
                 (message_count, last_message_at_ms) = (
                     SELECT COUNT(*), MAX(m.sent_at_ms)
                     FROM chat c JOIN message m ON m.chat_id = c.chat_id
                     WHERE c.conversation_id = ?1)
             WHERE conversation_id = ?1",
        )?
        .execute(params![
            conversation,
            representative,
            chats[&representative].display_name(),
            is_group[&representative] || several_people,
        ])?;
    }
    Ok(())
}

/// Chats of different devices that have a message in common, which makes them the
/// same chat (#37). A message that one device has in several chats doesn't say
/// which of them it is. Nor does one whose chats are all on one device, which
/// keeps them apart itself.
fn chats_sharing_messages(tx: &Transaction<'_>) -> rusqlite::Result<Vec<(i32, i32)>> {
    let sources: i64 = tx.query_row("SELECT COUNT(*) FROM source", [], |r| r.get(0))?;
    if sources < 2 {
        return Ok(vec![]);
    }
    pairs(
        tx,
        "WITH shared AS (
             SELECT l.message_guid FROM message_chat_raw l
             JOIN chat_source s ON s.chat_guid = l.chat_guid
             GROUP BY l.message_guid
             HAVING COUNT(DISTINCT l.chat_guid) > 1 AND COUNT(*) = COUNT(DISTINCT s.source_id))
         SELECT DISTINCT a.chat_id, b.chat_id
         FROM shared
         JOIN message_chat_raw x ON x.message_guid = shared.message_guid
         JOIN message_chat_raw y ON y.message_guid = shared.message_guid
         JOIN chat a ON a.guid = x.chat_guid
         JOIN chat b ON b.guid = y.chat_guid
         WHERE a.chat_id < b.chat_id",
    )
}

fn pairs(tx: &Transaction<'_>, sql: &str) -> rusqlite::Result<Vec<(i32, i32)>> {
    tx.prepare(sql)?
        .query_map([], |row| Ok((small(row.get(0)?)?, small(row.get(1)?)?)))?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(groups: &[&[i64]], current: &[(i64, i64)]) -> Vec<(Option<i64>, Vec<i64>)> {
        let groups: Vec<_> = groups.iter().map(|g| g.iter().copied().collect()).collect();
        assign(&groups, &current.iter().copied().collect())
            .into_iter()
            .map(|a| (a.id, a.absorbed))
            .collect()
    }

    #[test]
    fn ids_stay_with_their_members() {
        assert_eq!(
            run(&[&[1, 2], &[3], &[4]], &[(1, 10), (2, 10), (3, 11)]),
            [(Some(10), vec![]), (Some(11), vec![]), (None, vec![])]
        );
    }

    #[test]
    fn the_oldest_id_survives_a_merge() {
        assert_eq!(
            run(&[&[1, 2, 3]], &[(1, 12), (2, 10), (3, 11)]),
            [(Some(10), vec![11, 12])]
        );
    }

    #[test]
    fn the_part_with_the_oldest_member_keeps_the_id() {
        assert_eq!(
            run(&[&[2], &[1, 3]], &[(1, 10), (2, 10), (3, 10)]),
            [(None, vec![]), (Some(10), vec![])]
        );
    }

    #[test]
    fn links_collapse_to_one_chat_per_set() {
        let canonical = canonical_chats(&[(1, 5), (2, 5), (2, 7), (8, 9)]);
        for chat in [1, 2, 5, 7] {
            assert_eq!(canonical[&chat], 1);
        }
        assert_eq!((canonical[&8], canonical[&9]), (8, 8));
    }
}
