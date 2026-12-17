//! Structural equality helpers for `Transcript::merge_from` (ignoring transient `part_gen` stamps).

use super::super::{Assistant, AssistantCold, Compaction, Message, Part};

pub(super) fn message_eq(a: &Message, b: &Message) -> bool {
    match (a, b) {
        (Message::User { id: ai, text: at }, Message::User { id: bi, text: bt }) => {
            ai == bi && at == bt
        }
        (Message::Assistant(a), Message::Assistant(b)) => assistant_eq(a, b),
        (
            Message::Note {
                id: ai,
                text: at,
                failed: af,
                step: as_,
            },
            Message::Note {
                id: bi,
                text: bt,
                failed: bf,
                step: bs,
            },
        ) => ai == bi && at == bt && af == bf && assistant_eq(as_, bs),
        (
            Message::Compaction(Compaction {
                id: ai,
                status: ast,
                manual: am,
                summary: asu,
                tokens: at,
                native: an,
                error: ae,
                created: ac,
            }),
            Message::Compaction(Compaction {
                id: bi,
                status: bst,
                manual: bm,
                summary: bsu,
                tokens: bt,
                native: bn,
                error: be,
                created: bc,
            }),
        ) => {
            ai == bi
                && ast == bst
                && am == bm
                && asu == bsu
                && at == bt
                && an == bn
                && ae == be
                && ac == bc
        }
        (Message::Notice(a), Message::Notice(b)) => a == b,
        _ => false,
    }
}

fn assistant_cold_eq(a: Option<&AssistantCold>, b: Option<&AssistantCold>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(c), None) | (None, Some(c)) => {
            let AssistantCold {
                details,
                text_phases,
                error,
                failure,
                retry,
                changed,
                tokens_overflow: _,
            } = c;
            *details == crate::model::HistoryDetails::Full && text_phases.is_empty()
                && error.is_none()
                && failure.is_none()
                && retry.is_none()
                && changed.is_empty()
        }
        (
            Some(AssistantCold {
                details: ad,
                text_phases: atp,
                error: ae,
                failure: af,
                retry: ar,
                changed: ach,
                tokens_overflow: _,
            }),
            Some(AssistantCold {
                details: bd,
                text_phases: btp,
                error: be,
                failure: bf,
                retry: br,
                changed: bch,
                tokens_overflow: _,
            }),
        ) => ad == bd && atp == btp && ae == be && af == bf && ar == br && ach == bch,
    }
}

fn assistant_eq(a: &Assistant, b: &Assistant) -> bool {
    let Assistant {
        id: ai,
        completed: ac,
        parts: ap,
        cost: aco,
        tokens: _,
        created: acr,
        first_token: aft,
        streamed: as_,
        model: am,
        agent: aag,
        cold: acold,
    } = a;
    let Assistant {
        id: bi,
        completed: bc,
        parts: bp,
        cost: bco,
        tokens: _,
        created: bcr,
        first_token: bft,
        streamed: bs,
        model: bm,
        agent: bag,
        cold: bcold,
    } = b;
    ai == bi
        && ac == bc
        && acr == bcr
        && aft == bft
        && as_ == bs
        && aco.to_bits() == bco.to_bits()
        && a.tokens() == b.tokens()
        && assistant_cold_eq(acold.as_deref(), bcold.as_deref())
        && am == bm
        && aag == bag
        && ap.len() == bp.len()
        && ap.iter().zip(bp.iter()).all(|(x, y)| part_eq(x, y))
}

fn part_eq(a: &Part, b: &Part) -> bool {
    match (a, b) {
        (Part::Text { text: x }, Part::Text { text: y }) => x == y,
        (
            Part::Reasoning {
                text: xt,
                started: xs,
                completed: xc,
            },
            Part::Reasoning {
                text: yt,
                started: ys,
                completed: yc,
            },
        ) => xt == yt && xs == ys && xc == yc,
        (Part::Tool(x), Part::Tool(y)) => {
            x.id == y.id
                && x.name == y.name
                && x.status == y.status
                && x.files() == y.files()
                && x.payload == y.payload
        }
        _ => false,
    }
}
