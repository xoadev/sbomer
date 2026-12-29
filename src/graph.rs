use std::collections::HashSet;
use std::hash::Hash;

/// The nodes that are reached from some, themselves included, by what follows each one.
pub fn reachable<Node: Copy + Eq + Hash, Next: IntoIterator<Item = Node>>(
    mut pending: Vec<Node>,
    next: impl Fn(Node) -> Result<Next, String>,
) -> Result<HashSet<Node>, String> {
    let mut reached = HashSet::new();
    while let Some(node) = pending.pop() {
        if reached.insert(node) {
            pending.extend(next(node)?);
        }
    }
    Ok(reached)
}
