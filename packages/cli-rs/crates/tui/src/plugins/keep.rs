//! Shared retained and hidden nodes for built-in slot surfaces.

use opencode_plugin::abi::v2::Node;

/// What a built-in's slot surface answers when nothing it shows changed: its last tree, kept whole by the host with no
/// work, as a 1.x render's `Render::Keep`. The surface's root carries the id `root`.
pub(crate) fn kept(root: &str) -> Node {
    Node::keep(root)
}

pub(crate) fn hidden(root: &str) -> Node {
    Node::column(Vec::new()).visible(false).with_id(root)
}

/// The read state of the sessions a sidebar section showed last, newest first: shown again for one of them, the section
/// keeps what it read at the tail, also while that session's transcript is away from it.
pub(crate) fn recent<T>(states: &mut Vec<T>, current: impl Fn(&T) -> bool, new: impl FnOnce() -> T) -> &mut T {
    let state = match states.iter().position(current) {
        Some(at) => states.remove(at),
        None => new(),
    };
    states.insert(0, state);
    states.truncate(8);
    &mut states[0]
}
