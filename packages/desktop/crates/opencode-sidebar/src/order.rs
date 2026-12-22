//! Order strings: a list's items sort by them, and one always fits between two others, so moving
//! an item changes only that item.

use serde_json::{Map, Value};

use crate::Item;

const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// The order in `value`'s `field`, or the first there is when it's not one this can place items
/// around.
pub(crate) fn of(value: &Map<String, Value>, field: &str) -> String {
    let order = value.get(field).and_then(Value::as_str).unwrap_or_default();
    if order.bytes().all(|b| DIGITS.contains(&b)) { order.to_owned() } else { String::new() }
}

fn digit(order: &str, at: usize) -> Option<usize> {
    let byte = order.as_bytes().get(at)?;
    DIGITS.iter().position(|d| d == byte)
}

/// Two digits that keep devices adding at the same place from picking the same order. Never `0`,
/// which would leave no room before it.
fn random_tail() -> [char; 2] {
    let mut bytes = [0u8; 2];
    // Without randomness two devices can pick the same order, and the session's ID settles it.
    getrandom::fill(&mut bytes).ok();
    bytes.map(|b| char::from(DIGITS[1 + usize::from(b) % (DIGITS.len() - 1)]))
}

/// An order after `low` and before `high`, which must sort in that order.
fn between(low: Option<&str>, high: Option<&str>) -> String {
    let mut result = String::new();
    let mut top = high;
    let mut at = 0;
    loop {
        let from = low.and_then(|l| digit(l, at)).unwrap_or(0);
        let to = top.and_then(|t| digit(t, at)).unwrap_or(DIGITS.len());
        if to > from + 1 {
            // At either end of a list, step by one so a long list keeps short orders.
            let next = match (low, high) {
                (None, Some(_)) if top.is_some() => to - 1,
                (Some(_), None) => from + 1,
                _ => (from + to) / 2,
            };
            result.push(char::from(DIGITS[next]));
            result.extend(random_tail());
            return result;
        }
        result.push(char::from(DIGITS[from]));
        if to == from + 1 {
            top = None;
        }
        at += 1;
    }
}

/// Where a new item goes in a list.
struct Placed {
    order: String,
    /// Items after it that shared its neighbor's order, with new ones.
    moved: Vec<Item>,
}

/// The order for a new item at `index` of the sorted `list`, which doesn't have it.
fn place(list: &[Item], index: usize) -> Placed {
    let index = index.min(list.len());
    let before = index.checked_sub(1).map(|i| list[i].order.as_str());
    let rest = &list[index..];
    let tied = before.map_or(0, |b| rest.iter().take_while(|item| item.order.as_str() <= b).count());
    let after = rest.get(tied).map(|item| item.order.as_str());
    let order = between(before, after);
    let mut moved = Vec::with_capacity(tied);
    let mut last = order.clone();
    for item in &rest[..tied] {
        last = between(Some(&last), after);
        moved.push(Item { order: last.clone(), ..item.clone() });
    }
    Placed { order, moved }
}

/// The edits that turn the sorted `list` into `wanted`, as items with new orders. Moving one item
/// gives one edit, whichever way it moved.
pub fn arrange(list: &[Item], wanted: &[(&str, &str)]) -> Vec<Item> {
    let is = |item: &Item, want: (&str, &str)| item.server == want.0 && item.id == want.1;
    let mut now: Vec<Item> = Vec::new();
    for item in list {
        // Nothing sorts before an item without an order, so it is placed like a new one.
        if !item.order.is_empty() && wanted.iter().any(|want| is(item, *want)) {
            now.push(item.clone());
        }
    }
    let mut edits: Vec<Item> = Vec::new();
    for (index, want) in wanted.iter().enumerate() {
        if now.get(index).is_some_and(|item| is(item, *want)) {
            continue;
        }
        // The wanted item is next, so the one before it is what moved: it is placed later.
        if now.get(index + 1).is_some_and(|item| is(item, *want)) {
            now.remove(index);
            continue;
        }
        if let Some(from) = now.iter().position(|item| is(item, *want)) {
            now.remove(from);
        }
        let placed = place(&now, index);
        let item = Item { server: want.0.to_owned(), id: want.1.to_owned(), order: placed.order };
        for (at, moved) in placed.moved.into_iter().enumerate() {
            now[index + at] = moved.clone();
            edits.push(moved);
        }
        now.insert(index, item.clone());
        edits.push(item);
    }
    edits
}
