//! A provider's mark beside its name (Manage models), as Desktop's `ProviderModelIcon`
//! (`provider-group.tsx:23-47`).

use rune::Icon;
use rune_theme_opencode::provider_icons;

/// The mark for the provider of a row `key` ("provider:model"). A provider with no mark of its
/// own by id tries its id without a `console-` prefix, hyphens or suffix, then takes Desktop's
/// stand-in, its custom provider mark ([`CUSTOM`]).
/// Google AI Ultra plan mark (`packages/ui/src/assets/icons/provider/google-ai-plan.svg`, `opencode#67447`).
pub static GOOGLE_AI_PLAN: Icon = Icon {
    name: "google-ai-plan",
    view: 40.0,
    body: r#"<path d="M37 20.034C27.8809 20.5837 20.5808 27.8809 20.0326 37H19.966C19.4163 27.8809 12.1177 20.5837 3 20.034V19.9674C12.1191 19.4163 19.4163 12.1191 19.966 3H20.0326C20.5822 12.1191 27.8809 19.4163 37 19.9674V20.034Z" fill="currentColor"/>"#,
};

/// Resolves the provider logo to show for `provider_id`, or `None` when it has none of its own
/// (`packages/app/src/providers/provider-icon.ts` `providerIconID`, `opencode#68460`).
/// Tries a `model_id` vendor prefix first (`anthropic/claude-opus-4` on a gateway shows Anthropic's),
/// then `canonical`, then `canonical` without `-token-plan`, then `provider_id` without `console-`.
pub fn icon_for(provider_id: &str, canonical: Option<&str>, model_id: Option<&str>) -> Option<&'static Icon> {
    let vendor = model_id.and_then(|m| m.split_once('/').map(|(v, _)| v));
    let canonical_base = canonical.and_then(|c| c.strip_suffix("-token-plan"));
    let bare = provider_id.strip_prefix("console-").unwrap_or(provider_id);
    [vendor, canonical, canonical_base, Some(bare)]
        .into_iter()
        .flatten()
        // Desktop never draws its `synthetic` mark for a provider (`provider-icon.ts:15`).
        .filter(|id| !id.is_empty() && *id != "synthetic")
        .find_map(|id| {
            if id == "google-ai-plan" {
                Some(&GOOGLE_AI_PLAN)
            } else {
                provider_icons::named(id)
            }
        })
}

pub fn mark(key: &str) -> &'static Icon {
    let id = key.split(':').next().unwrap_or("");
    let bare = id.strip_prefix("console-").unwrap_or(id);
    if id == "google-ai-plan" || bare == "google-ai-plan" {
        return &GOOGLE_AI_PLAN;
    }
    [id, bare, &bare.replace('-', ""), bare.split('-').next().unwrap_or(bare)]
        .into_iter()
        // Desktop never draws its `synthetic` mark for a provider (`provider-group.tsx:33`).
        .filter(|id| *id != "synthetic")
        .find_map(provider_icons::named)
        .unwrap_or(&CUSTOM)
}

/// Desktop's mark for a provider it has no icon for (`providers/custom-managed-provider.svg`,
/// `provider-group.tsx:23-47`), less its backdrop blur.
pub static CUSTOM: Icon = Icon {
    name: "custom-managed-provider",
    view: 16.0,
    body: r##"<defs><linearGradient id="cmp0" x1="7.99996" y1="1.33496" x2="7.99996" y2="14.665" gradientUnits="userSpaceOnUse"><stop stop-color="white"/><stop offset="1" stop-color="white" stop-opacity="0"/></linearGradient><linearGradient id="cmp1" x1="7.99988" y1="3.62598" x2="7.99988" y2="12.3737" gradientUnits="userSpaceOnUse"><stop stop-color="white" stop-opacity="0.8"/><stop offset="1" stop-color="white" stop-opacity="0.5"/></linearGradient><clipPath id="cmpc"><rect x="1.33496" y="1.33496" width="13.33" height="13.33" rx="1.66625"/></clipPath></defs><g clip-path="url(#cmpc)"><rect x="1.33496" y="1.33496" width="13.33" height="13.33" rx="1.66625" fill="#3A3A3A"/><rect x="1.33496" y="1.33496" width="13.33" height="13.33" rx="1.66625" fill="url(#cmp0)" fill-opacity="0.2"/><circle cx="7.99988" cy="7.99988" r="4.26977" stroke="#808080" stroke-width="0.208281"/><circle cx="7.99993" cy="7.99993" r="2.2786" stroke="#808080" stroke-width="0.208281"/><rect x="1.38703" y="7.94782" width="13.2259" height="0.104141" stroke="#808080" stroke-width="0.104141"/><rect x="1.38703" y="12.2176" width="13.2259" height="0.104141" stroke="#808080" stroke-width="0.104141"/><rect x="1.38703" y="3.67805" width="13.2259" height="0.104141" stroke="#808080" stroke-width="0.104141"/><rect x="7.94782" y="1.38703" width="0.104141" height="13.2259" stroke="#808080" stroke-width="0.104141"/><rect x="3.67805" y="1.38703" width="0.104141" height="13.2259" stroke="#808080" stroke-width="0.104141"/><rect x="12.2176" y="1.38703" width="0.104141" height="13.2259" stroke="#808080" stroke-width="0.104141"/><rect x="0.930816" y="1.00439" width="0.104141" height="19.8909" transform="rotate(-45 0.930816 1.00439)" stroke="#808080" stroke-width="0.104141"/><rect x="14.9958" y="0.930572" width="0.104141" height="19.8909" transform="rotate(45 14.9958 0.930572)" stroke="#808080" stroke-width="0.104141"/><path d="M8 3.73047C10.3541 3.73055 12.2695 5.64586 12.2695 8C12.2695 10.3541 10.3541 12.2695 8 12.2695C7.25389 12.2695 6.55544 12.071 5.94434 11.7324H5.94531L7.18457 10.1377C7.43838 10.2348 7.71265 10.291 8 10.291C9.26359 10.291 10.2909 9.26329 10.291 8C10.291 7.763 10.2451 7.54049 10.1807 7.33105L10.1367 7.18945L10.0186 7.27832L8.75879 8.22363H8.22656L7.80469 7.80566C7.80396 7.79142 7.80278 7.77391 7.80176 7.75391C7.79891 7.69808 7.79481 7.6227 7.79102 7.5459C7.78495 7.42322 7.77957 7.29979 7.77734 7.24023L8.72168 5.98145L8.81055 5.86328L8.66895 5.81934C8.45944 5.7548 8.23708 5.709 8 5.70898C6.73632 5.70898 5.70898 6.73661 5.70898 8C5.709 8.2865 5.76377 8.56025 5.86035 8.81348L4.2666 10.0547H4.26562C3.92743 9.4439 3.73049 8.74556 3.73047 8C3.73047 5.64581 5.64581 3.73047 8 3.73047Z" fill="url(#cmp1)" stroke="white" stroke-width="0.208281"/></g>"##,
};
