//! Desktop `App::shown_transcript_stamp` adapter over
//! `opencode_runtime::transcript_edits::child_summary`.

use opencode_runtime::transcript_edits::child_summary::{
    ChildStampCache, ChildSummary, FamilyEntry, LastStampMemo, MAX_CHILD_SUMMARIES,
    STAMP_CACHE_KEPT,
};

use crate::App;

impl App {
    /// Stamp for `"timeline-fade"` covering `shown`'s own transcript plus the exact summary bits
    /// mounted subagent cards can read from loaded child transcripts via `agent_run` (last tool
    /// step, completion/error transitions, and once idle the first line of the child's final
    /// answer — never child text/reasoning token deltas while running).
    pub(crate) fn shown_transcript_stamp(&self, shown: &str) -> (u64, u64, u64) {
        let t_stamp = (rune::Tracked::id(&self.transcripts), rune::Tracked::version(&self.transcripts));
        let s_stamp = crate::session_cost::sessions_structural_version(self);
        let r_stamp = (rune::Tracked::id(&self.running), rune::Tracked::version(&self.running));
        let mut cache = self.transcript_edits.stamp_cache.borrow_mut();
        let tick = cache.next_tick();
        let last_pos = cache.last.iter().position(|m| m.shown == shown);
        if let Some(idx) = last_pos {
            let m = &mut cache.last[idx];
            if m.transcripts == t_stamp && m.sessions == s_stamp && m.running == r_stamp {
                m.last_used = tick;
                return m.out;
            }
        }
        let transcripts = rune::Tracked::untracked(&self.transcripts);
        let own = self.transcript_edits.own_version(t_stamp.0, t_stamp.1, shown, transcripts.contains_key(shown));
        let keys_ep = self.transcript_edits.keys_epoch(t_stamp.0, t_stamp.1);
        let fam_pos = cache.family.iter().position(|f| f.shown == shown);
        let fam_idx = match fam_pos {
            Some(idx) if cache.family[idx].keys_epoch == keys_ep && cache.family[idx].sessions == s_stamp => {
                cache.family[idx].last_used = tick;
                idx
            }
            existing => {
                let mut kids: Vec<String> = transcripts
                    .keys()
                    .filter(|cid| {
                        cid.as_str() != shown
                            && self.session_untracked(cid).is_some_and(|info| {
                                info.parent.as_deref() == Some(shown) || self.descends(cid, shown)
                            })
                    })
                    .cloned()
                    .collect();
                kids.sort_unstable();
                if let Some(idx) = existing {
                    let f = &mut cache.family[idx];
                    f.keys_epoch = keys_ep;
                    f.sessions = s_stamp;
                    f.kids = kids;
                    f.last_used = tick;
                    idx
                } else {
                    let entry = FamilyEntry {
                        shown: shown.to_owned(),
                        keys_epoch: keys_ep,
                        sessions: s_stamp,
                        kids,
                        last_used: tick,
                    };
                    if cache.family.len() >= STAMP_CACHE_KEPT {
                        let victim = cache
                            .family
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, f)| f.last_used)
                            .map_or(0, |(i, _)| i);
                        cache.family[victim] = entry;
                        victim
                    } else {
                        cache.family.push(entry);
                        cache.family.len() - 1
                    }
                }
            }
        };
        let running = rune::Tracked::untracked(&self.running);
        let ChildStampCache { ref family, ref mut per_child, .. } = *cache;
        let mut child_acc: u64 = 0;
        let mut mutated_cache = false;
        for cid in &family[fam_idx].kids {
            let Some(ct) = transcripts.get(cid) else { continue };
            let c_sum_ver = self.transcript_edits.summary_version(t_stamp.0, t_stamp.1, cid, true);
            let c_set_ver = self.transcript_edits.settled_version(t_stamp.0, t_stamp.1, cid, true);
            let is_running = running.contains(cid);
            let hash = match per_child.get_mut(cid) {
                Some(entry) => {
                    let (h, resized) = entry.update(
                        ct,
                        is_running,
                        c_sum_ver,
                        c_set_ver,
                        tick,
                        |since| {
                            self.transcript_edits
                                .summary_changed_from(t_stamp.0, t_stamp.1, cid, true, since)
                        },
                        crate::agent_rows::step_of_summary,
                    );
                    mutated_cache |= resized;
                    h
                }
                None => {
                    let entry = ChildSummary::new(
                        cid,
                        ct,
                        c_sum_ver,
                        c_set_ver,
                        is_running,
                        tick,
                        crate::agent_rows::step_of_summary,
                    );
                    let h = entry.last_hash;
                    per_child.insert(cid.clone(), entry);
                    mutated_cache = true;
                    h
                }
            };
            child_acc = child_acc.wrapping_add(hash);
        }
        if mutated_cache || cache.per_child.len() > MAX_CHILD_SUMMARIES {
            cache.prune_and_bound(transcripts, tick);
        }
        let out = (t_stamp.0, own, child_acc);
        if let Some(idx) = last_pos {
            let m = &mut cache.last[idx];
            m.transcripts = t_stamp;
            m.sessions = s_stamp;
            m.running = r_stamp;
            m.out = out;
            m.last_used = tick;
        } else {
            let memo = LastStampMemo {
                shown: shown.to_owned(),
                transcripts: t_stamp,
                sessions: s_stamp,
                running: r_stamp,
                out,
                last_used: tick,
            };
            if cache.last.len() >= STAMP_CACHE_KEPT {
                let victim = cache
                    .last
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, m)| m.last_used)
                    .map_or(0, |(i, _)| i);
                cache.last[victim] = memo;
            } else {
                cache.last.push(memo);
            }
        }
        out
    }
}
