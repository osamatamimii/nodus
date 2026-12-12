//! A rail read as a list, top to bottom, as the phone's Rails tab shows it
//! (27 MOB-180): its tickets by what they need, then the places of those
//! that moved on. Unlike the stations (RAIL-197), it doesn't depend on the
//! rail's width.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use nodus_domain::{BoardRail, BoardTicket};

use super::order::Tickets;
use super::stations::{moved_to, places};

/// One line of a rail read as a list (27 MOB-180): a ticket on it, or the
/// place of one that moved on, with the rail it went to from here.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed<'a> {
    pub ticket: &'a BoardTicket,
    pub moved_to: Option<String>,
}

/// One line to put in order, with when it came onto the rail.
struct Item<'a> {
    ticket: &'a BoardTicket,
    moved_to: Option<String>,
}

impl Item<'_> {
    /// The rail's order (RAIL-041). A place's ticket has left, so it goes
    /// by when it was made.
    fn order(&self, other: &Self) -> Ordering {
        let since = |i: &Self| {
            if i.moved_to.is_some() {
                i.ticket.created_at
            } else {
                i.ticket.since
            }
        };
        since(self)
            .total_cmp(&since(other))
            .then(self.ticket.number.cmp(&other.ticket.number))
    }
}

/// A rail read as a list, top to bottom (27 MOB-180): its tickets row by
/// row, each a row below what it needs on the rail and in the rail's order
/// within a row (RAIL-041); then the places of the tickets that moved on
/// (RAIL-048), in the rail's order.
pub fn listed<'a>(rail: &BoardRail, tickets: &Tickets<'a>) -> Vec<Listed<'a>> {
    let mut items: Vec<Item<'a>> = tickets
        .on_rail(&rail.id)
        .into_iter()
        .map(|ticket| Item { ticket, moved_to: None })
        .chain(places(rail, tickets).into_iter().map(|ticket| Item {
            ticket,
            moved_to: Some(moved_to(ticket, &rail.id).to_owned()),
        }))
        .collect();
    items.sort_by(Item::order);
    let rows = need_rows(&items);
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (items[i].moved_to.is_some(), rows[i], i));
    order
        .into_iter()
        .map(|i| Listed {
            ticket: items[i].ticket,
            moved_to: items[i].moved_to.clone(),
        })
        .collect()
}

/// Each item's row: one below the lowest of its needs on this rail.
fn need_rows(items: &[Item<'_>]) -> Vec<usize> {
    let index: HashMap<&str, usize> = items
        .iter()
        .enumerate()
        .map(|(i, t)| (t.ticket.id.as_str(), i))
        .collect();
    let needs: Vec<Vec<usize>> = items
        .iter()
        .map(|item| {
            let mut out: Vec<usize> = Vec::new();
            for n in &item.ticket.needs {
                if let Some(&i) = index.get(n.as_str())
                    && !out.contains(&i)
                {
                    out.push(i);
                }
            }
            out
        })
        .collect();
    let mut rows: Vec<Option<usize>> = vec![None; items.len()];
    for i in 0..items.len() {
        row_of(i, &needs, &mut rows, &mut HashSet::new());
    }
    rows.into_iter().map(|r| r.unwrap_or(0)).collect()
}

/// The row of needs item `i` is in; a loop (which is refused, TICKET-024)
/// counts as no need.
fn row_of(i: usize, needs: &[Vec<usize>], rows: &mut [Option<usize>], visiting: &mut HashSet<usize>) -> usize {
    if let Some(r) = rows[i] {
        return r;
    }
    if !visiting.insert(i) {
        return 0;
    }
    let mut row = 0;
    for &n in &needs[i] {
        if !visiting.contains(&n) {
            row = row.max(row_of(n, needs, rows, visiting) + 1);
        }
    }
    visiting.remove(&i);
    rows[i] = Some(row);
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::{rail, ticket};

    fn needing(id: &str, number: u32, needs: &[&str]) -> BoardTicket {
        BoardTicket {
            needs: needs.iter().map(|n| (*n).to_owned()).collect(),
            ..ticket(id, number, "code")
        }
    }

    /// 27 MOB-180: a rail read as a list goes row by row, in the rail's
    /// order within a row, whatever its width; the places of tickets that
    /// moved on come last, with where each went.
    #[test]
    fn mob_180_a_rail_reads_as_a_list_in_needs_order() {
        let mut gone = needing("gone", 1, &[]);
        gone.rail = "review".into();
        gone.passed = vec!["code".into()];
        let a = needing("a", 2, &[]);
        let b = needing("b", 3, &["a"]);
        let c = needing("c", 4, &[]);
        let d = needing("d", 5, &["b", "gone"]);
        let e = needing("e", 6, &[]);
        let all = [&gone, &a, &b, &c, &d, &e];
        let ids = |rail: &BoardRail| {
            listed(rail, &Tickets::new(all))
                .iter()
                .map(|l| (l.ticket.id.clone(), l.moved_to.clone()))
                .collect::<Vec<_>>()
        };
        let want = vec![
            ("a".to_owned(), None),
            ("c".to_owned(), None),
            ("e".to_owned(), None),
            ("b".to_owned(), None),
            ("d".to_owned(), None),
            ("gone".to_owned(), Some("review".to_owned())),
        ];
        assert_eq!(ids(&rail("code")), want);
        let narrow = BoardRail {
            w: BoardRail::MIN_W,
            ..rail("code")
        };
        assert_eq!(ids(&narrow), want, "one column reads the same");
        // On another rail, only its own.
        let review = listed(&rail("review"), &Tickets::new(all));
        assert_eq!(review.len(), 1);
        assert_eq!(
            (review[0].ticket.id.as_str(), review[0].moved_to.as_deref()),
            ("gone", None)
        );
    }
}
