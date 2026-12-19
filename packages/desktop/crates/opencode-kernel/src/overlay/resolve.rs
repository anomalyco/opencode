//! Start-up validation and deterministic Kahn topological resolution for [`super::OverlayDispatcher`].

use std::collections::{BTreeSet, HashMap, HashSet};

use super::dispatcher::{
    DispatchTable, EscapeBand, EscapeEntry, KeyBand, KeyedEntry, OverlayLayer, RenderedEntry,
};

struct OverlaySpec<'a> {
    id: &'static str,
    layer: Option<OverlayLayer>,
    above: &'a [&'static str],
    key_band: Option<KeyBand>,
    after_key: &'a [&'static str],
    has_render: bool,
    has_key: bool,
}

struct EscapeSpec<'a> {
    id: &'static str,
    band: EscapeBand,
    after: &'a [&'static str],
}

struct ResolvedOrder {
    rendered: Vec<Vec<usize>>,
    keyed: Vec<Vec<usize>>,
    escape: Vec<Vec<usize>>,
}

#[track_caller]
pub(super) fn resolve_table<S>(table: &mut DispatchTable<S>) {
    let overlays: Vec<OverlaySpec<'_>> = table
        .pending_overlays
        .iter()
        .map(|reg| OverlaySpec {
            id: reg.id,
            layer: reg.layer,
            above: reg.above.as_slice(),
            key_band: reg.key_band,
            after_key: reg.after_key.as_slice(),
            has_render: reg.render.is_some(),
            has_key: reg.on_key.is_some(),
        })
        .collect();
    let escape: Vec<EscapeSpec<'_>> = table
        .pending_escape
        .iter()
        .map(|layer| EscapeSpec { id: layer.id, band: layer.band, after: layer.after.as_slice() })
        .collect();
    let order = resolve_plan(&table.layers, &table.key_bands, &table.escape_bands, &overlays, &escape);

    table.rendered.clear();
    table.rendered_ranges.clear();
    for (&layer, bucket) in table.layers.iter().zip(order.rendered) {
        let start = table.rendered.len();
        for idx in bucket {
            let reg = &table.pending_overlays[idx];
            if let Some(render) = reg.render {
                table.rendered.push(RenderedEntry { id: reg.id, layer: layer.name, is_open: reg.is_open, render });
            }
        }
        table.rendered_ranges.push((layer, start..table.rendered.len()));
    }

    table.keyed.clear();
    table.keyed_ranges.clear();
    for (&band, bucket) in table.key_bands.iter().zip(order.keyed) {
        let start = table.keyed.len();
        for idx in bucket {
            let reg = &table.pending_overlays[idx];
            if let Some(on_key) = reg.on_key {
                table.keyed.push(KeyedEntry { id: reg.id, band: band.name, on_key });
            }
        }
        table.keyed_ranges.push((band, start..table.keyed.len()));
    }

    table.escape_resolved.clear();
    for (&band, bucket) in table.escape_bands.iter().zip(order.escape) {
        for idx in bucket {
            let layer = &table.pending_escape[idx];
            table.escape_resolved.push(EscapeEntry {
                id: layer.id,
                band: band.name,
                is_open: layer.is_open,
                on_escape: layer.on_escape,
            });
        }
    }

    table.dismiss.clear();
    for reg in &table.pending_overlays {
        if let Some(on_dismiss) = reg.on_dismiss {
            table.dismiss.push((reg.id, on_dismiss));
        }
    }
}

#[track_caller]
#[inline(never)]
fn resolve_plan(
    layers: &[OverlayLayer],
    key_bands: &[KeyBand],
    escape_bands: &[EscapeBand],
    overlays: &[OverlaySpec<'_>],
    escape: &[EscapeSpec<'_>],
) -> ResolvedOrder {
    let key_band_names: Vec<&'static str> = key_bands.iter().map(|b| b.name).collect();
    let layer_names: Vec<&'static str> = layers.iter().map(|l| l.name).collect();
    let escape_band_names: Vec<&'static str> = escape_bands.iter().map(|b| b.name).collect();
    let key_band_rank = index_unique("key band", &key_band_names);
    let layer_rank = index_unique("overlay layer", &layer_names);
    let escape_band_rank = index_unique("escape band", &escape_band_names);

    for layer in layers {
        assert!(
            key_band_rank.contains_key(layer.default_key_band.name),
            "overlay dispatcher: layer '{}' default_key_band '{}' is not declared",
            layer.name,
            layer.default_key_band.name
        );
    }

    let mut overlay_by_id: HashMap<&'static str, usize> = HashMap::with_capacity(overlays.len());
    for (idx, reg) in overlays.iter().enumerate() {
        assert!(overlay_by_id.insert(reg.id, idx).is_none(), "overlay dispatcher: duplicate overlay id '{}'", reg.id);
        if !reg.has_render {
            assert!(
                reg.above.is_empty(),
                "overlay dispatcher: overlay '{}' declares `above` edges without a render callback",
                reg.id
            );
        }
        if !reg.has_key {
            assert!(
                reg.key_band.is_none() && reg.after_key.is_empty(),
                "overlay dispatcher: overlay '{}' declares key band or `after_key` edges without a key callback",
                reg.id
            );
        }
    }

    ResolvedOrder {
        rendered: resolve_render(&layer_names, &layer_rank, overlays, &overlay_by_id),
        keyed: resolve_keys(&key_band_names, &layer_rank, &key_band_rank, overlays, &overlay_by_id),
        escape: resolve_escape(&escape_band_names, &escape_band_rank, escape),
    }
}

#[track_caller]
fn index_unique(kind: &str, names: &[&'static str]) -> HashMap<&'static str, usize> {
    let mut map = HashMap::with_capacity(names.len());
    for (rank, &name) in names.iter().enumerate() {
        assert!(map.insert(name, rank).is_none(), "overlay dispatcher: duplicate {kind} '{name}'");
    }
    map
}

struct GraphDiag {
    cycle: &'static str,
    item: &'static str,
    self_verb: &'static str,
    missing: &'static str,
    unranked: &'static str,
    later_verb: &'static str,
    bucket: &'static str,
}

struct GraphNode<'a> {
    id: &'static str,
    deps: &'a [&'static str],
    rank: Option<usize>,
    priority: usize,
}

/// Validates intra/cross-bucket ordering edges and runs deterministic Kahn topological sort per
/// bucket, returning the resolved item indices for each bucket in order.
#[track_caller]
#[inline(never)]
fn kahn_buckets(
    diag: &GraphDiag,
    by_id: &HashMap<&'static str, usize>,
    nodes: &[GraphNode<'_>],
    bucket_names: &[&'static str],
) -> Vec<Vec<usize>> {
    let n = nodes.len();
    let bucket_count = bucket_names.len();
    let mut in_degree = vec![0usize; n];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); bucket_count];

    for (idx, node) in nodes.iter().enumerate() {
        let Some(rank) = node.rank else { continue };
        buckets[rank].push(idx);
        let id = node.id;
        let mut seen = HashSet::new();
        for &dep in node.deps {
            assert!(dep != id, "overlay dispatcher: {} cycle: '{id}' {}", diag.cycle, diag.self_verb);
            let Some(&dep_idx) = by_id.get(dep) else {
                panic!("overlay dispatcher: {} '{id}' {} '{dep}'", diag.item, diag.missing);
            };
            let Some(dep_rank) = nodes[dep_idx].rank else {
                panic!("overlay dispatcher: {} '{id}' {} '{dep}'", diag.item, diag.unranked);
            };
            if dep_rank > rank {
                panic!(
                    "overlay dispatcher: {} '{id}' ({}) {} '{dep}' in later {} ({})",
                    diag.item, bucket_names[rank], diag.later_verb, diag.bucket, bucket_names[dep_rank]
                );
            }
            if dep_rank == rank && seen.insert(dep) {
                outgoing[dep_idx].push(idx);
                in_degree[idx] += 1;
            }
        }
    }

    let mut ordered = Vec::with_capacity(bucket_count);
    for (rank, bucket) in buckets.iter().enumerate() {
        let mut ready: BTreeSet<(usize, &'static str)> = BTreeSet::new();
        for &idx in bucket {
            if in_degree[idx] == 0 {
                ready.insert((nodes[idx].priority, nodes[idx].id));
            }
        }
        let mut out = Vec::with_capacity(bucket.len());
        while let Some((_, id)) = ready.pop_first() {
            let idx = by_id[id];
            out.push(idx);
            for &next in &outgoing[idx] {
                in_degree[next] -= 1;
                if in_degree[next] == 0 {
                    ready.insert((nodes[next].priority, nodes[next].id));
                }
            }
        }
        if out.len() < bucket.len() {
            let mut stuck: Vec<&'static str> = bucket
                .iter()
                .copied()
                .filter(|&idx| in_degree[idx] > 0)
                .map(|idx| nodes[idx].id)
                .collect();
            stuck.sort_unstable();
            panic!(
                "overlay dispatcher: {} cycle in {} '{}' involving: {}",
                diag.cycle,
                diag.bucket,
                bucket_names[rank],
                stuck.join(", ")
            );
        }
        ordered.push(out);
    }
    ordered
}

#[track_caller]
fn resolve_render(
    layer_names: &[&'static str],
    layer_rank: &HashMap<&'static str, usize>,
    overlays: &[OverlaySpec<'_>],
    overlay_by_id: &HashMap<&'static str, usize>,
) -> Vec<Vec<usize>> {
    let mut nodes: Vec<GraphNode<'_>> = Vec::with_capacity(overlays.len());
    for reg in overlays {
        let rank = if reg.has_render {
            let Some(layer) = reg.layer else {
                panic!("overlay dispatcher: renderable overlay '{}' has no declared OverlayLayer", reg.id);
            };
            let Some(&rank) = layer_rank.get(layer.name) else {
                panic!("overlay dispatcher: overlay '{}' targets undeclared layer '{}'", reg.id, layer.name);
            };
            Some(rank)
        } else {
            None
        };
        nodes.push(GraphNode { id: reg.id, deps: reg.above, rank, priority: 0 });
    }

    const DIAG: GraphDiag = GraphDiag {
        cycle: "render",
        item: "overlay",
        self_verb: "cannot draw above itself",
        missing: "draws above missing overlay",
        unranked: "draws above non-rendered overlay",
        later_verb: "cannot draw above",
        bucket: "layer",
    };
    kahn_buckets(&DIAG, overlay_by_id, &nodes, layer_names)
}

#[track_caller]
fn resolve_keys(
    key_band_names: &[&'static str],
    layer_rank: &HashMap<&'static str, usize>,
    key_band_rank: &HashMap<&'static str, usize>,
    overlays: &[OverlaySpec<'_>],
    overlay_by_id: &HashMap<&'static str, usize>,
) -> Vec<Vec<usize>> {
    let mut nodes: Vec<GraphNode<'_>> = Vec::with_capacity(overlays.len());
    for reg in overlays {
        let rank = if reg.has_key {
            let Some(band) = reg.key_band.or_else(|| reg.layer.map(|l| l.default_key_band)) else {
                panic!(
                    "overlay dispatcher: keyed overlay '{}' has no OverlayLayer or explicit KeyBand; use `with_key_in`",
                    reg.id
                );
            };
            let Some(&rank) = key_band_rank.get(band.name) else {
                panic!("overlay dispatcher: overlay '{}' targets undeclared key band '{}'", reg.id, band.name);
            };
            Some(rank)
        } else {
            None
        };
        let visual_rank = reg.layer.and_then(|l| layer_rank.get(l.name).copied());
        // Higher visual layers handle keys first automatically; non-rendered overlays (`None`) run
        // after rendered overlays in the same band. Map `Some(r)` to `usize::MAX - 1 - r` and
        // `None` to `usize::MAX` so `BTreeSet::pop_first` matches `Reverse(Option<usize>)`.
        // Lexicographical id breaks ties deterministically.
        let priority = visual_rank.map_or(usize::MAX, |r| usize::MAX - 1 - r);
        nodes.push(GraphNode { id: reg.id, deps: reg.after_key, rank, priority });
    }

    const DIAG: GraphDiag = GraphDiag {
        cycle: "key",
        item: "overlay",
        self_verb: "cannot run after itself",
        missing: "runs key after missing overlay",
        unranked: "runs key after keyless overlay",
        later_verb: "cannot run key after",
        bucket: "band",
    };
    kahn_buckets(&DIAG, overlay_by_id, &nodes, key_band_names)
}

#[track_caller]
fn resolve_escape(
    escape_band_names: &[&'static str],
    band_rank: &HashMap<&'static str, usize>,
    escape: &[EscapeSpec<'_>],
) -> Vec<Vec<usize>> {
    let n = escape.len();
    let mut by_id: HashMap<&'static str, usize> = HashMap::with_capacity(n);
    let mut nodes: Vec<GraphNode<'_>> = Vec::with_capacity(n);
    for (idx, layer) in escape.iter().enumerate() {
        assert!(by_id.insert(layer.id, idx).is_none(), "overlay dispatcher: duplicate escape layer id '{}'", layer.id);
        let Some(&rank) = band_rank.get(layer.band.name) else {
            panic!("overlay dispatcher: escape layer '{}' targets undeclared band '{}'", layer.id, layer.band.name);
        };
        nodes.push(GraphNode { id: layer.id, deps: layer.after, rank: Some(rank), priority: 0 });
    }

    const DIAG: GraphDiag = GraphDiag {
        cycle: "escape",
        item: "escape layer",
        self_verb: "cannot run after itself",
        missing: "depends on missing layer",
        unranked: "depends on unranked layer",
        later_verb: "cannot run after",
        bucket: "band",
    };
    kahn_buckets(&DIAG, &by_id, &nodes, escape_band_names)
}
