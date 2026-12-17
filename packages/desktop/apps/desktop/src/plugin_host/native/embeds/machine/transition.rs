use super::{
    EmbedDocMeta, EmbedEffect, EmbedEvent, EmbedPhase, EmbedTarget, EngineSyncPayload, HtmlInjection,
    pick_title, validate_embed_url,
};

/// Pure transition function for [`EmbedPhase`].
pub fn step(phase: &mut EmbedPhase, event: EmbedEvent) -> Vec<EmbedEffect> {
    let mut effects = Vec::new();
    match event {
        EmbedEvent::Navigate(target) => {
            let Some(tab_id) = phase.tab_id() else {
                if let EmbedPhase::Unavailable { url, .. } = phase {
                    *url = target.display_url().to_owned();
                    effects.push(EmbedEffect::EmitChanged);
                }
                return effects;
            };
            let (doc, html, nav_url) = match *target {
                EmbedTarget::Url(url) => (phase.next_doc(url.clone()), HtmlInjection::None, url),
                EmbedTarget::Html { display_url, html } => {
                    (phase.next_doc(display_url), HtmlInjection::Pending(html), "about:blank".to_owned())
                }
            };
            *phase = EmbedPhase::Loading { tab_id, doc, html };
            effects.push(EmbedEffect::NavigateTab { tab_id, url: nav_url });
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::NavigateRefused { url, error } => {
            if matches!(phase, EmbedPhase::Closed | EmbedPhase::Unavailable { .. }) {
                return effects;
            }
            let tab_id = phase.tab_id();
            let doc = phase.next_doc(url);
            *phase = EmbedPhase::Error { tab_id, doc, error };
            if let Some(tab_id) = tab_id {
                effects.push(EmbedEffect::NavigateTab { tab_id, url: "about:blank".to_owned() });
            }
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::Reload => match phase {
            EmbedPhase::Ready { tab_id, doc, inline_html } => {
                // Navigate back to a fresh `about:blank` realm before re-injecting inline HTML
                // so top-level `let`/`const` declarations never collide and disconnected
                // sidecars wait cleanly for readiness.
                let (tid, doc, html) = (*tab_id, std::mem::take(doc), HtmlInjection::from_inline(inline_html.take()));
                effects.push(if html.is_inline() {
                    EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() }
                } else {
                    EmbedEffect::ReloadTab(tid)
                });
                *phase = EmbedPhase::Loading { tab_id: tid, doc, html };
                effects.push(EmbedEffect::EmitChanged);
            }
            EmbedPhase::Loading { tab_id, .. } => effects.push(EmbedEffect::ReloadTab(*tab_id)),
            EmbedPhase::Error { tab_id: Some(tid), .. } => effects.push(EmbedEffect::ReloadTab(*tid)),
            EmbedPhase::Unavailable { .. } | EmbedPhase::Error { tab_id: None, .. } | EmbedPhase::Closed => {}
        },
        EmbedEvent::Back => {
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::BackTab(tid));
            }
        }
        EmbedEvent::Forward => {
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::ForwardTab(tid));
            }
        }
        EmbedEvent::HtmlInjectionDispatched => {
            if let EmbedPhase::Loading { html, .. } = phase {
                html.mark_dispatched();
            }
        }
        EmbedEvent::HtmlInjected => {
            if let EmbedPhase::Loading { tab_id, doc, html } = phase {
                let tid = *tab_id;
                let doc = std::mem::take(doc);
                let inline_html = std::mem::replace(html, HtmlInjection::None).into_html();
                *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html };
                effects.push(EmbedEffect::EmitChanged);
            }
        }
        EmbedEvent::HtmlInjectFailed(error) => {
            let tab_id = phase.tab_id();
            let doc = phase.next_doc(phase.url().to_owned());
            *phase = EmbedPhase::Error { tab_id, doc, error };
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::EngineSync(sync) => {
            let EngineSyncPayload { url, title, loading, can_go_back, can_go_forward, error } = *sync;
            // Enforce embed URL policy on engine-reported navigations too (redirects, meta
            // refresh, `location.href`, or link clicks to disallowed non-loopback http:// or
            // banned schemes are reset to `about:blank` and reported as `Error`).
            let is_inline_blank = (matches!(phase, EmbedPhase::Loading { html, .. } if html.is_inline())
                || matches!(phase, EmbedPhase::Ready { inline_html: Some(_), .. }))
                && url.eq_ignore_ascii_case("about:blank");
            let already_errored_url = matches!(phase, EmbedPhase::Error { doc, .. } if doc.url == url);
            if !already_errored_url && !is_inline_blank && !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                let disallowed = match validate_embed_url(&url) {
                    Ok(EmbedTarget::Url(_)) => None,
                    Ok(EmbedTarget::Html { .. }) => Some("Embedded page cannot redirect to data: URLs.".to_owned()),
                    Err(reason) => Some(reason),
                };
                if let Some(reason) = disallowed
                    && let Some(tid) = phase.tab_id()
                {
                    let doc = EmbedDocMeta {
                        url,
                        title: pick_title(phase.title(), &title),
                        can_go_back,
                        can_go_forward,
                    };
                    *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: reason };
                    effects.push(EmbedEffect::NavigateTab { tab_id: tid, url: "about:blank".to_owned() });
                    effects.push(EmbedEffect::EmitChanged);
                    return effects;
                }
            }
            let before = phase.version_hash();
            match phase {
                EmbedPhase::Loading { tab_id, doc, html } => {
                    let (tid, is_inline) = (*tab_id, html.is_inline());
                    if let Some(err) = error {
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: err };
                    } else if is_inline {
                        doc.update(None, &title, can_go_back, can_go_forward);
                    } else if !loading {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html: None };
                    } else {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                    }
                }
                EmbedPhase::Ready { tab_id, doc, inline_html } => {
                    let tid = *tab_id;
                    let is_inline = inline_html.is_some() && url.eq_ignore_ascii_case("about:blank");
                    if let Some(err) = error {
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Error { tab_id: Some(tid), doc, error: err };
                    } else if loading && !is_inline {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Loading { tab_id: tid, doc, html: HtmlInjection::None };
                    } else {
                        if !is_inline {
                            *inline_html = None;
                        }
                        doc.update((!is_inline).then_some(url), &title, can_go_back, can_go_forward);
                    }
                }
                EmbedPhase::Error { tab_id: Some(tid), doc, .. } => {
                    let tid = *tid;
                    if error.is_none() && !loading && !url.eq_ignore_ascii_case("about:blank") && doc.url != url {
                        doc.update(Some(url), &title, can_go_back, can_go_forward);
                        let doc = std::mem::take(doc);
                        *phase = EmbedPhase::Ready { tab_id: tid, doc, inline_html: None };
                    } else if !title.is_empty() && title != "New tab" {
                        doc.title = title;
                    }
                }
                EmbedPhase::Unavailable { .. } | EmbedPhase::Error { tab_id: None, .. } | EmbedPhase::Closed => {}
            }
            if phase.version_hash() != before {
                effects.push(EmbedEffect::EmitChanged);
            }
        }
        EmbedEvent::Close => {
            if matches!(phase, EmbedPhase::Closed) {
                return effects;
            }
            if let Some(tid) = phase.tab_id() {
                effects.push(EmbedEffect::CloseTab(tid));
            }
            *phase = EmbedPhase::Closed;
            effects.push(EmbedEffect::EmitChanged);
        }
        EmbedEvent::EngineClosed => {
            if !matches!(phase, EmbedPhase::Closed) {
                *phase = EmbedPhase::Closed;
                effects.push(EmbedEffect::EmitChanged);
            }
        }
    }
    effects
}
