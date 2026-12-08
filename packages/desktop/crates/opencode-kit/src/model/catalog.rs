//! Provider model catalog metadata and native attachment capabilities.

/// One selectable model from `/api/provider`.
#[derive(Clone, Debug)]
pub struct Model {
    pub key: String,
    pub id: String,
    pub provider: String,
    /// What the model's group header says: its provider's name from `/api/provider`, or the
    /// provider's id when the server names it nothing better.
    pub group: String,
    pub name: String,
    pub variants: Vec<String>,
    /// Left out of the list unless Manage models shows it (Desktop's default `visible`).
    pub hidden: bool,
    /// OpenCode's free models (Desktop's `isFreeModel`).
    pub free: bool,
    /// Named "(latest)" by the server: its row says Latest (`models.tsx:110`).
    pub latest: bool,
    /// When the server says the model was released (epoch milliseconds, 0 when it gives no
    /// date): the picker lists the newest release first.
    pub released: i64,
    /// What it reads, in Desktop's order (text, image, pdf, audio, video), and whether it calls
    /// tools: the flyout's summary under its efforts (`details.tsx:32-43`).
    pub inputs: Vec<String>,
    pub tools: bool,
}

/// What a model reads natively besides text (`AttachmentDestination.input`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachmentInput {
    pub image: bool,
    pub pdf: bool,
}

/// The free models' group key when paid OpenCode models are listed too, so the two keep their own
/// collapsed states (`packages/app/src/providers/models/picker-sections.ts` `FREE_GROUP_KEY`).
pub const FREE_GROUP_KEY: &str = "free:opencode";

/// A provider (or synthetic free) group of models.
pub struct ModelGroup<'a> {
    pub category: String,
    pub items: Vec<&'a Model>,
}

/// Paid/non-free provider groups plus an optional synthetic Free group (`splitFreeModels`,
/// `packages/app/src/providers/models/picker-sections.ts`).
pub struct FreeSplit<'a> {
    pub groups: Vec<ModelGroup<'a>>,
    pub free: Option<ModelGroup<'a>>,
}

/// Takes free models out of their provider into a group of their own, which lists last. When
/// OpenCode has no paid models listed, the free group keeps `"opencode"` as its key so its
/// collapsed state and a Settings › Providers reveal of OpenCode still find it.
pub fn split_free_models<'a>(groups: Vec<(String, Vec<&'a Model>)>) -> FreeSplit<'a> {
    let mut paid: Vec<ModelGroup<'a>> = Vec::with_capacity(groups.len());
    let mut free_items: Vec<&'a Model> = Vec::new();
    for (category, items) in groups {
        let mut kept: Vec<&'a Model> = Vec::new();
        for m in items {
            if m.free {
                free_items.push(m);
            } else {
                kept.push(m);
            }
        }
        if !kept.is_empty() {
            paid.push(ModelGroup { category, items: kept });
        }
    }
    let free = (!free_items.is_empty()).then(|| {
        let has_paid_opencode = paid.iter().any(|g| g.category == "opencode");
        ModelGroup {
            category: if has_paid_opencode { FREE_GROUP_KEY.to_owned() } else { "opencode".to_owned() },
            items: free_items,
        }
    });
    FreeSplit { groups: paid, free }
}
