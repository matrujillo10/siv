//! Linear-time cycle analysis for `acyclic(rel)` / `reaches(x, x, via: rel)`.
//!
//! The relation's tuples are loaded once into a [`Graph`] (nodes interned in lexicographic order,
//! adjacency sorted and de-duplicated, so every result is deterministic), strongly connected
//! components are computed with an *iterative* Tarjan (no recursion, so a 10^6-node chain cannot
//! overflow the stack), and a node lies on a cycle iff its component has more than one node or
//! it has a self-loop.

use std::collections::VecDeque;

/// A directed graph over string ids. Node `i` is the `i`-th id in lexicographic order.
pub(super) struct Graph {
    names: Vec<String>,
    adj: Vec<Vec<u32>>,
}

impl Graph {
    /// Builds the graph of the given `(from, to)` edges. Duplicate edges are collapsed.
    pub(super) fn from_edges(edges: &[(String, String)]) -> Graph {
        let mut names: Vec<&str> = Vec::with_capacity(edges.len() * 2);
        for (a, b) in edges {
            names.push(a);
            names.push(b);
        }
        names.sort_unstable();
        names.dedup();
        let index = |s: &str| names.binary_search(&s).expect("interned above") as u32;
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); names.len()];
        for (a, b) in edges {
            adj[index(a) as usize].push(index(b));
        }
        for out in &mut adj {
            out.sort_unstable();
            out.dedup();
        }
        let names = names.into_iter().map(str::to_owned).collect();
        Graph { names, adj }
    }

    pub(super) fn len(&self) -> usize {
        self.names.len()
    }

    pub(super) fn name(&self, i: u32) -> &str {
        &self.names[i as usize]
    }

    /// Strongly connected components (iterative Tarjan): `comp[v]` is `v`'s component id.
    fn components(&self) -> Vec<u32> {
        const UNSEEN: u32 = u32::MAX;
        let n = self.len();
        let mut index = vec![UNSEEN; n];
        let mut low = vec![0u32; n];
        let mut comp = vec![UNSEEN; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<u32> = Vec::new();
        // DFS frames: (node, index of the next child to visit).
        let mut frames: Vec<(u32, usize)> = Vec::new();
        let mut next_index = 0u32;
        let mut next_comp = 0u32;

        for root in 0..n as u32 {
            if index[root as usize] != UNSEEN {
                continue;
            }
            index[root as usize] = next_index;
            low[root as usize] = next_index;
            next_index += 1;
            stack.push(root);
            on_stack[root as usize] = true;
            frames.push((root, 0));
            while let Some(&(v, child)) = frames.last() {
                let vi = v as usize;
                if let Some(&w) = self.adj[vi].get(child) {
                    frames.last_mut().expect("frame exists").1 += 1;
                    let wi = w as usize;
                    if index[wi] == UNSEEN {
                        index[wi] = next_index;
                        low[wi] = next_index;
                        next_index += 1;
                        stack.push(w);
                        on_stack[wi] = true;
                        frames.push((w, 0));
                    } else if on_stack[wi] {
                        low[vi] = low[vi].min(index[wi]);
                    }
                    continue;
                }
                // All children done: close `v`.
                if low[vi] == index[vi] {
                    loop {
                        let w = stack.pop().expect("Tarjan stack holds the open component");
                        on_stack[w as usize] = false;
                        comp[w as usize] = next_comp;
                        if w == v {
                            break;
                        }
                    }
                    next_comp += 1;
                }
                frames.pop();
                if let Some(&(parent, _)) = frames.last() {
                    let pi = parent as usize;
                    low[pi] = low[pi].min(low[vi]);
                }
            }
        }
        comp
    }

    /// `cyclic[v]` is true iff `v` lies on a directed cycle (a self-loop counts), i.e. iff the
    /// path-of-at-least-one-edge relation `reaches(v, v)` holds.
    pub(super) fn cyclic_nodes(&self) -> Vec<bool> {
        let comp = self.components();
        let mut size = vec![0u32; self.len()];
        for &c in &comp {
            size[c as usize] += 1;
        }
        (0..self.len())
            .map(|v| size[comp[v] as usize] > 1 || self.adj[v].binary_search(&(v as u32)).is_ok())
            .collect()
    }

    /// A shortest cycle through `start` (which must be cyclic), as `start, .., start`; ties are
    /// broken by node order, so the result is deterministic. BFS over the whole graph is fine: the
    /// cycle lies inside `start`'s component, and a shortest path back to `start` cannot leave it.
    pub(super) fn cycle_through(&self, start: u32) -> Vec<u32> {
        let mut parent = vec![u32::MAX; self.len()];
        let mut seen = vec![false; self.len()];
        let mut queue = VecDeque::new();
        // Seed with start's successors so reaching `start` again closes a real (>= 1 edge) cycle.
        for &w in &self.adj[start as usize] {
            if w == start {
                return vec![start, start];
            }
            if !seen[w as usize] {
                seen[w as usize] = true;
                parent[w as usize] = start;
                queue.push_back(w);
            }
        }
        while let Some(v) = queue.pop_front() {
            for &w in &self.adj[v as usize] {
                if w == start {
                    // `v` is the last node before closing; walk the BFS tree back to `start`.
                    let mut middle = vec![v];
                    let mut cur = v;
                    while parent[cur as usize] != start {
                        cur = parent[cur as usize];
                        middle.push(cur);
                    }
                    middle.reverse();
                    let mut path = vec![start];
                    path.extend(middle);
                    path.push(start);
                    return path;
                }
                if !seen[w as usize] {
                    seen[w as usize] = true;
                    parent[w as usize] = v;
                    queue.push_back(w);
                }
            }
        }
        unreachable!("cycle_through called on a node that is not on a cycle")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(edges: &[(&str, &str)]) -> Graph {
        let e: Vec<(String, String)> = edges
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect();
        Graph::from_edges(&e)
    }

    fn cyclic_names(g: &Graph) -> Vec<String> {
        g.cyclic_nodes()
            .iter()
            .enumerate()
            .filter(|(_, c)| **c)
            .map(|(i, _)| g.name(i as u32).to_string())
            .collect()
    }

    fn cycle_names(g: &Graph, start: &str) -> Vec<String> {
        let s = (0..g.len() as u32).find(|&i| g.name(i) == start).unwrap();
        g.cycle_through(s)
            .into_iter()
            .map(|i| g.name(i).to_string())
            .collect()
    }

    #[test]
    fn empty_and_acyclic_graphs_have_no_cyclic_nodes() {
        assert!(cyclic_names(&g(&[])).is_empty());
        assert!(cyclic_names(&g(&[("a", "b"), ("b", "c"), ("a", "c")])).is_empty());
    }

    #[test]
    fn self_loops_and_small_cycles() {
        assert_eq!(cyclic_names(&g(&[("a", "a")])), ["a"]);
        assert_eq!(
            cyclic_names(&g(&[("a", "b"), ("b", "a"), ("b", "c")])),
            ["a", "b"]
        );
        assert_eq!(
            cyclic_names(&g(&[("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")])),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn several_components_are_independent() {
        let graph = g(&[
            ("a", "b"),
            ("b", "a"), // SCC {a, b}
            ("b", "c"),
            ("c", "d"),
            ("d", "e"),
            ("e", "c"), // SCC {c, d, e}
            ("e", "f"),
            ("f", "f"), // self-loop
            ("f", "g"),
            ("x", "y"), // acyclic island
        ]);
        assert_eq!(
            cyclic_names(&graph),
            ["a", "b", "c", "d", "e", "f"],
            "g, x, y are not on a cycle"
        );
    }

    #[test]
    fn witness_is_a_shortest_cycle_and_deterministic() {
        let graph = g(&[("a", "b"), ("b", "c"), ("c", "a"), ("a", "c"), ("c", "b")]);
        // a -> c -> a is shorter than a -> b -> c -> a.
        assert_eq!(cycle_names(&graph, "a"), ["a", "c", "a"]);
        assert_eq!(cycle_names(&graph, "b"), ["b", "c", "b"]);
        assert_eq!(cycle_names(&g(&[("s", "s")]), "s"), ["s", "s"]);
        let ring = g(&[("a", "b"), ("b", "c"), ("c", "d"), ("d", "a")]);
        assert_eq!(cycle_names(&ring, "c"), ["c", "d", "a", "b", "c"]);
        assert_eq!(cycle_names(&ring, "c"), cycle_names(&ring, "c"));
    }

    #[test]
    fn deep_chain_does_not_overflow_the_stack() {
        let n = 300_000;
        let edges: Vec<(String, String)> = (0..n - 1)
            .map(|i| (format!("{i:07}"), format!("{:07}", i + 1)))
            .collect();
        let chain = Graph::from_edges(&edges);
        assert_eq!(chain.len(), n);
        assert!(chain.cyclic_nodes().iter().all(|c| !c));
    }

    #[test]
    fn big_ring_is_one_component() {
        let n = 200_000;
        let edges: Vec<(String, String)> = (0..n)
            .map(|i| (format!("{i:07}"), format!("{:07}", (i + 1) % n)))
            .collect();
        let ring = Graph::from_edges(&edges);
        assert!(ring.cyclic_nodes().iter().all(|c| *c));
        let cycle = ring.cycle_through(0);
        assert_eq!(cycle.len(), n + 1);
        assert_eq!(cycle.first(), cycle.last());
    }
}
