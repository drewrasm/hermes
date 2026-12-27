//! Which attachments from different devices are the same item (#37).
//!
//! Message guids match between devices, attachment guids don't, so we look for
//! each attachment among those the same message has on the other device. A wrong
//! match could hide a missing file, so anything unclear is left unmatched.
//! Rules: `docs/schema.md` > Matching across devices.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use imessage_database::rusqlite::{self, Transaction, params};

/// An attachment as one source has it, in one message.
#[derive(Debug, Clone)]
struct Item {
    id: i64,
    source: i64,
    kind: String,
    name: Option<String>,
    size: i64,
    /// The bubble it is in.
    part: Option<i64>,
}

/// Match the attachments of every message that several sources have.
pub(super) fn save(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let sources: i64 = tx.query_row("SELECT COUNT(*) FROM source", [], |r| r.get(0))?;
    if sources < 2 {
        return Ok(());
    }
    let mut groups = Groups::default();
    let mut statement = tx.prepare(
        "SELECT l.message_guid, a.attachment_id, s.source_id, a.media_kind, a.transfer_name,
                coalesce(a.declared_bytes, 0), ma.part_index
         FROM message_attachment_raw l
         JOIN attachment_source s ON s.attachment_guid = l.attachment_guid
         LEFT JOIN attachment a ON a.guid = l.attachment_guid
         LEFT JOIN message m ON m.guid = l.message_guid
         LEFT JOIN message_attachment ma
                ON ma.message_id = m.message_id AND ma.attachment_id = a.attachment_id
         ORDER BY l.message_guid, s.source_id, a.attachment_id",
    )?;
    let mut rows = statement.query([])?;
    let mut message = String::new();
    // `None` if one didn't parse: we can't tell what is unique without it.
    let mut items: Option<Vec<Item>> = Some(vec![]);
    while let Some(row) = rows.next()? {
        let guid: String = row.get(0)?;
        if guid != message {
            groups.add(&items.take().unwrap_or_default());
            message = guid;
            items = Some(vec![]);
        }
        match row.get::<_, Option<i64>>(1)? {
            Some(id) => {
                if let Some(items) = &mut items {
                    items.push(Item {
                        id,
                        source: row.get(2)?,
                        kind: row.get(3)?,
                        name: row.get(4)?,
                        size: row.get(5)?,
                        part: row.get(6)?,
                    });
                }
            }
            None => items = None,
        }
    }
    groups.add(&items.unwrap_or_default());

    let found = groups.same_as();
    let before: BTreeMap<i64, i64> = tx
        .prepare("SELECT attachment_id, same_as FROM attachment WHERE same_as IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for id in before.keys().chain(found.keys()).collect::<BTreeSet<_>>() {
        if before.get(id) != found.get(id) {
            tx.prepare_cached("UPDATE attachment SET same_as = ?2 WHERE attachment_id = ?1")?
                .execute(params![id, found.get(id)])?;
        }
    }
    Ok(())
}

/// Pairs that are surely the same, given all the attachments one message has on
/// two devices.
fn pairs(a: &[&Item], b: &[&Item]) -> Vec<(i64, i64)> {
    // A guid both devices have is one row already.
    let shared = |id: i64| a.iter().any(|x| x.id == id) && b.iter().any(|y| y.id == id);
    if let ([x], [y]) = (a, b) {
        return if x.id != y.id && x.kind == y.kind {
            vec![(x.id, y.id)]
        } else {
            vec![]
        };
    }
    let count = |side: &[&Item], same: &dyn Fn(&Item) -> bool| {
        side.iter().filter(|item| same(item)).count()
    };
    let same_name = |x: &Item, y: &Item| {
        if x.name != y.name || x.name.as_deref().unwrap_or_default().is_empty() {
            return false;
        }
        let named = |item: &Item| item.name == x.name;
        match (count(a, &named), count(b, &named)) {
            (1, 1) => true,
            // The same name again: tell them apart by bubble.
            (n, m) if n == m => {
                let in_bubble = |item: &Item| named(item) && item.part == x.part;
                x.part.is_some()
                    && x.part == y.part
                    && count(a, &in_bubble) == 1
                    && count(b, &in_bubble) == 1
            }
            _ => false,
        }
    };
    let same_size = |x: &Item, y: &Item| {
        let sized = |item: &Item| item.size == x.size;
        x.size > 0 && x.size == y.size && count(a, &sized) == 1 && count(b, &sized) == 1
    };
    let mut likely = Vec::new();
    for x in a.iter().filter(|x| !shared(x.id)) {
        for y in b.iter().filter(|y| !shared(y.id)) {
            if x.kind == y.kind && (same_name(x, y) || same_size(x, y)) {
                likely.push((x.id, y.id));
            }
        }
    }
    // If the name says one thing and the size another, we don't know.
    likely
        .iter()
        .filter(|(x, y)| likely.iter().filter(|(p, q)| p == x || q == y).count() == 1)
        .copied()
        .collect()
}

/// Attachments put together, over all messages and sources.
#[derive(Default)]
struct Groups {
    root: HashMap<i64, i64>,
    /// By root: the members, and the sources they are from.
    members: HashMap<i64, (BTreeSet<i64>, BTreeSet<i64>)>,
}

impl Groups {
    /// Add one message's attachments, sorted by source.
    fn add(&mut self, items: &[Item]) {
        let by_source: Vec<Vec<&Item>> = items
            .chunk_by(|a, b| a.source == b.source)
            .map(|chunk| chunk.iter().collect())
            .collect();
        if by_source.len() < 2 {
            return;
        }
        for item in items {
            let root = *self.root.entry(item.id).or_insert(item.id);
            let (members, sources) = self.members.entry(root).or_default();
            members.insert(item.id);
            sources.insert(item.source);
        }
        for (index, a) in by_source.iter().enumerate() {
            for b in &by_source[index + 1..] {
                for (x, y) in pairs(a, b) {
                    self.join(x, y);
                }
            }
        }
    }

    /// Two rows of one source are two items, whatever a third source suggests.
    fn join(&mut self, x: i64, y: i64) {
        let (x, y) = (self.root[&x], self.root[&y]);
        if x == y || !self.members[&x].1.is_disjoint(&self.members[&y].1) {
            return;
        }
        let (keep, drop) = (x.min(y), x.max(y));
        let (members, sources) = self.members.remove(&drop).unwrap_or_default();
        for member in &members {
            self.root.insert(*member, keep);
        }
        let kept = self.members.entry(keep).or_default();
        kept.0.extend(members);
        kept.1.extend(sources);
    }

    /// The oldest row of its item, for every other row.
    fn same_as(&self) -> BTreeMap<i64, i64> {
        self.root
            .iter()
            .filter(|(id, root)| id != root)
            .map(|(id, root)| (*id, *root))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(id, kind, name, size, bubble)`
    type Given<'a> = (i64, &'a str, &'a str, i64, Option<i64>);

    fn side(source: i64, given: &[Given<'_>]) -> Vec<Item> {
        given
            .iter()
            .map(|(id, kind, name, size, part)| Item {
                id: *id,
                source,
                kind: (*kind).into(),
                name: (!name.is_empty()).then(|| (*name).into()),
                size: *size,
                part: *part,
            })
            .collect()
    }

    fn matched(sides: &[&[Given<'_>]]) -> Vec<(i64, i64)> {
        let items: Vec<Item> = sides
            .iter()
            .zip(1..)
            .flat_map(|(given, source)| side(source, given))
            .collect();
        let mut groups = Groups::default();
        groups.add(&items);
        groups.same_as().into_iter().collect()
    }

    #[test]
    fn one_on_each_device_matches_if_the_kind_does() {
        let mac = [(1, "image", "a.heic", 10, Some(0))];
        assert_eq!(
            matched(&[&mac, &[(2, "image", "b.jpeg", 20, None)]]),
            [(2, 1)]
        );
        assert_eq!(matched(&[&mac, &[(2, "video", "a.heic", 10, Some(0))]]), []);
    }

    #[test]
    fn several_match_by_a_unique_name_or_size_in_any_order() {
        let mac = [
            (1, "image", "a", 10, Some(0)),
            (2, "image", "b", 20, Some(1)),
            (3, "image", "c", 30, Some(2)),
        ];
        let phone = [
            (4, "image", "x", 30, Some(0)),
            (5, "image", "b", 99, Some(1)),
            (6, "image", "a", 98, Some(2)),
        ];
        assert_eq!(matched(&[&mac, &phone]), [(4, 3), (5, 2), (6, 1)]);
    }

    /// The bubble alone was wrong for about one in twenty real attachments.
    #[test]
    fn the_same_bubble_alone_is_not_enough() {
        let mac = [
            (1, "image", "a", 10, Some(0)),
            (2, "image", "b", 20, Some(1)),
        ];
        let phone = [
            (3, "image", "c", 30, Some(0)),
            (4, "image", "d", 40, Some(1)),
        ];
        assert_eq!(matched(&[&mac, &phone]), []);
        // Nor is being the only one left.
        assert_eq!(matched(&[&mac, &phone[..1]]), []);
    }

    #[test]
    fn a_repeated_name_is_told_apart_by_bubble() {
        let mac = [(1, "image", "a", 0, Some(0)), (2, "image", "a", 0, Some(1))];
        let phone = [(3, "image", "a", 0, Some(1)), (4, "image", "a", 0, Some(0))];
        assert_eq!(matched(&[&mac, &phone]), [(3, 2), (4, 1)]);
        // One device has fewer, so we can't tell which is absent.
        let more = [mac[0], mac[1], (5, "image", "a", 0, Some(2))];
        assert_eq!(matched(&[&more, &phone]), []);
        let unknown = [(3, "image", "a", 0, None), (4, "image", "a", 0, None)];
        assert_eq!(matched(&[&mac, &unknown]), []);
    }

    #[test]
    fn a_name_and_a_size_that_disagree_match_nothing() {
        let mac = [
            (1, "image", "a", 10, Some(0)),
            (2, "image", "b", 20, Some(1)),
        ];
        let phone = [
            (3, "image", "a", 20, Some(0)),
            (4, "image", "c", 30, Some(1)),
        ];
        assert_eq!(matched(&[&mac, &phone]), []);
    }

    #[test]
    fn a_guid_both_devices_have_is_left_alone() {
        let mac = [(1, "image", "a", 10, None), (2, "image", "b", 20, None)];
        let phone = [(1, "image", "a", 10, None), (3, "image", "b", 20, None)];
        assert_eq!(matched(&[&mac, &phone]), [(3, 2)]);
        assert_eq!(matched(&[&mac[..1], &phone[..1]]), []);
    }

    #[test]
    fn three_devices_point_at_the_oldest_row() {
        let one = |id, name| [(id, "image", name, 10, None)];
        assert_eq!(
            matched(&[&one(5, "a"), &one(1, "b"), &one(3, "c")]),
            [(3, 1), (5, 1)]
        );
    }

    #[test]
    fn two_rows_of_one_device_never_join() {
        let mac = [(1, "image", "a", 0, None), (2, "image", "b", 0, None)];
        let mut groups = Groups::default();
        groups.add(&[side(1, &mac), side(2, &[(3, "image", "a", 0, None)])].concat());
        assert_eq!(groups.same_as(), [(3, 1)].into());
        groups.add(&[side(1, &mac[1..]), side(2, &[(3, "image", "b", 0, None)])].concat());
        assert_eq!(groups.same_as(), [(3, 1)].into());
    }
}
