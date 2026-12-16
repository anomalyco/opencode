//! Start-up validation and deterministic Kahn topological resolution for [`super::OverlayDispatcher`].

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};

use super::dispatcher::{DispatchTable, EscapeEntry, KeyedEntry, RenderedEntry};

#[track_caller]
pub(super) fn resolve_table<S>(table: &mut DispatchTable<S>) {
    let key_band_rank = index_unique("key band", table.key_bands.iter().map(|b| b.name));
    let layer_rank = index_unique("overlay layer", table.layers.iter().map(|l| l.name));
    let escape_band_rank = index_unique("escape band", table.escape_bands.iter().map(|b| b.name));

    for layer in &table.layers {
        assert!(
            key_band_rank.contains_key(layer.default_key_band.name),
            "overlay dispatcher: layer '{}' default_key_band '{}' is not declared",
            layer.name,
            layer.default_key_band.name
        );
    }

    let mut overlay_by_id: HashMap<&'static str, usize> = HashMap::with_capacity(table.pending_overlays.len());
    for (idx, reg) in table.pending_overlays.iter().enumerate() {
        assert!(overlay_by_id.insert(reg.id, idx).is_none(), "overlay dispatcher: duplicate overlay id '{}'", reg.id);
        if reg.render.is_none() {
            assert!(
                reg.above.is_empty(),
                "overlay dispatcher: overlay '{}' declares `above` edges without a render callback",
                reg.id
            );
        }
        if reg.on_key.is_none() {
            assert!(
                reg.key_band.is_none() && reg.after_key.is_empty(),
                "overlay dispatcher: overlay '{}' declares key band or `after_key` edges without a key callback",
                reg.id
            );
        }
    }

    resolve_render(table, &layer_rank, &overlay_by_id);
    resolve_keys(table, &layer_rank, &key_band_rank, &overlay_by_id);
    resolve_escape(table, &escape_band_rank);

    table.dismiss.clear();
    for reg in &table.pending_overlays {
        if let Some(on_dismiss) = reg.on_dismiss {
            table.dismiss.push((reg.id, on_dismiss));
        }
    }
}

#[track_caller]
fn index_unique(kind: &str, names: impl Iterator<Item = &'static str>) -> HashMap<&'static str, usize> {
    let mut map = HashMap::new();
    for (rank, name) in names.enumerate() {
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

/// Validates intra/cross-bucket ordering edges and runs deterministic Kahn topological sort per
/// bucket, returning the resolved item indices for each bucket in order.
#[track_caller]
#[allow(clippy::too_many_arguments)]
fn kahn_buckets<'a, K: Ord>(
    n: usize,
    bucket_count: usize,
    diag: &GraphDiag,
    by_id: &HashMap<&'static str, usize>,
    ranks: &[Option<usize>],
    id_of: impl Fn(usize) -> &'static str,
    deps_of: impl Fn(usize) -> &'a [&'static str],
    bucket_name: impl Fn(usize) -> &'static str,
    priority: impl Fn(usize) -> K,
) -> Vec<Vec<usize>> {
    let mut in_degree = vec![0usize; n];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); bucket_count];

    for (idx, rank) in ranks.iter().enumerate() {
        let Some(rank) = *rank else { continue };
        buckets[rank].push(idx);
        let id = id_of(idx);
        let mut seen = HashSet::new();
        for &dep in deps_of(idx) {
            assert!(dep != id, "overlay dispatcher: {} cycle: '{id}' {}", diag.cycle, diag.self_verb);
            let Some(&dep_idx) = by_id.get(dep) else {
                panic!("overlay dispatcher: {} '{id}' {} '{dep}'", diag.item, diag.missing);
            };
            let Some(dep_rank) = ranks[dep_idx] else {
                panic!("overlay dispatcher: {} '{id}' {} '{dep}'", diag.item, diag.unranked);
            };
            if dep_rank > rank {
                panic!(
                    "overlay dispatcher: {} '{id}' ({}) {} '{dep}' in later {} ({})",
                    diag.item,
                    bucket_name(rank),
                    diag.later_verb,
                    diag.bucket,
                    bucket_name(dep_rank)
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
        let mut ready: BTreeSet<(K, &'static str)> = BTreeSet::new();
        for &idx in bucket {
            if in_degree[idx] == 0 {
                ready.insert((priority(idx), id_of(idx)));
            }
        }
        let mut out = Vec::with_capacity(bucket.len());
        while let Some((_, id)) = ready.pop_first() {
            let idx = by_id[id];
            out.push(idx);
            for &next in &outgoing[idx] {
                in_degree[next] -= 1;
                if in_degree[next] == 0 {
                    ready.insert((priority(next), id_of(next)));
                }
            }
        }
        if out.len() < bucket.len() {
            let mut stuck: Vec<&'static str> = bucket
                .iter()
                .copied()
                .filter(|&idx| in_degree[idx] > 0)
                .map(&id_of)
                .collect();
            stuck.sort_unstable();
            panic!(
                "overlay dispatcher: {} cycle in {} '{}' involving: {}",
                diag.cycle,
                diag.bucket,
                bucket_name(rank),
                stuck.join(", ")
            );
        }
        ordered.push(out);
    }
    ordered
}

#[track_caller]
fn resolve_render<S>(
    table: &mut DispatchTable<S>,
    layer_rank: &HashMap<&'static str, usize>,
    overlay_by_id: &HashMap<&'static str, usize>,
) {
    let mut ranks: Vec<Option<usize>> = Vec::with_capacity(table.pending_overlays.len());
    for reg in &table.pending_overlays {
        if reg.render.is_some() {
            let Some(layer) = reg.layer else {
                panic!("overlay dispatcher: renderable overlay '{}' has no declared OverlayLayer", reg.id);
            };
            let Some(&rank) = layer_rank.get(layer.name) else {
                panic!("overlay dispatcher: overlay '{}' targets undeclared layer '{}'", reg.id, layer.name);
            };
            ranks.push(Some(rank));
        } else {
            ranks.push(None);
        }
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
    let ordered = kahn_buckets(
        table.pending_overlays.len(),
        table.layers.len(),
        &DIAG,
        overlay_by_id,
        &ranks,
        |i| table.pending_overlays[i].id,
        |i| table.pending_overlays[i].above.as_slice(),
        |r| table.layers[r].name,
        |_| (),
    );

    table.rendered.clear();
    table.rendered_ranges.clear();
    for (&layer, bucket) in table.layers.iter().zip(ordered) {
        let start = table.rendered.len();
        for idx in bucket {
            let reg = &table.pending_overlays[idx];
            if let Some(render) = reg.render {
                table.rendered.push(RenderedEntry { id: reg.id, layer: layer.name, render });
            }
        }
        table.rendered_ranges.push((layer, start..table.rendered.len()));
    }
}

#[track_caller]
fn resolve_keys<S>(
    table: &mut DispatchTable<S>,
    layer_rank: &HashMap<&'static str, usize>,
    key_band_rank: &HashMap<&'static str, usize>,
    overlay_by_id: &HashMap<&'static str, usize>,
) {
    let visual_ranks: Vec<Option<usize>> = table
        .pending_overlays
        .iter()
        .map(|reg| reg.layer.and_then(|l| layer_rank.get(l.name).copied()))
        .collect();
    let mut band_ranks: Vec<Option<usize>> = Vec::with_capacity(table.pending_overlays.len());
    for reg in &table.pending_overlays {
        if reg.on_key.is_some() {
            let Some(band) = reg.key_band.or_else(|| reg.layer.map(|l| l.default_key_band)) else {
                panic!(
                    "overlay dispatcher: keyed overlay '{}' has no OverlayLayer or explicit KeyBand; use `with_key_in`",
                    reg.id
                );
            };
            let Some(&rank) = key_band_rank.get(band.name) else {
                panic!("overlay dispatcher: overlay '{}' targets undeclared key band '{}'", reg.id, band.name);
            };
            band_ranks.push(Some(rank));
        } else {
            band_ranks.push(None);
        }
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
    // Higher visual layers handle keys first automatically; non-rendered overlays (`None`) run
    // after rendered overlays in the same band. Lexicographical id breaks ties deterministically.
    let ordered = kahn_buckets(
        table.pending_overlays.len(),
        table.key_bands.len(),
        &DIAG,
        overlay_by_id,
        &band_ranks,
        |i| table.pending_overlays[i].id,
        |i| table.pending_overlays[i].after_key.as_slice(),
        |r| table.key_bands[r].name,
        |i| Reverse(visual_ranks[i]),
    );

    table.keyed.clear();
    table.keyed_ranges.clear();
    for (&band, bucket) in table.key_bands.iter().zip(ordered) {
        let start = table.keyed.len();
        for idx in bucket {
            let reg = &table.pending_overlays[idx];
            if let Some(on_key) = reg.on_key {
                table.keyed.push(KeyedEntry { id: reg.id, band: band.name, on_key });
            }
        }
        table.keyed_ranges.push((band, start..table.keyed.len()));
    }
}

#[track_caller]
fn resolve_escape<S>(table: &mut DispatchTable<S>, band_rank: &HashMap<&'static str, usize>) {
    let n = table.pending_escape.len();
    let mut by_id: HashMap<&'static str, usize> = HashMap::with_capacity(n);
    let mut ranks: Vec<Option<usize>> = Vec::with_capacity(n);
    for (idx, layer) in table.pending_escape.iter().enumerate() {
        assert!(by_id.insert(layer.id, idx).is_none(), "overlay dispatcher: duplicate escape layer id '{}'", layer.id);
        let Some(&rank) = band_rank.get(layer.band.name) else {
            panic!("overlay dispatcher: escape layer '{}' targets undeclared band '{}'", layer.id, layer.band.name);
        };
        ranks.push(Some(rank));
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
    let ordered = kahn_buckets(
        n,
        table.escape_bands.len(),
        &DIAG,
        &by_id,
        &ranks,
        |i| table.pending_escape[i].id,
        |i| table.pending_escape[i].after.as_slice(),
        |r| table.escape_bands[r].name,
        |_| (),
    );

    table.escape_resolved.clear();
    for (&band, bucket) in table.escape_bands.iter().zip(ordered) {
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
}
