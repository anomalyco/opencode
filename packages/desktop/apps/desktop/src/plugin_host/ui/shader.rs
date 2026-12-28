//! `ui.shader` host node: applies a custom WGSL fragment shader (desktop, requires `shaders`)
//! and/or a `ColorMatrix` filter (desktop and `wasm32`) to its child subtree.
//! On `wasm32`, returns the filtered subtree before any native shader capability check or branch.

#![forbid(unsafe_code)]

use rune::{El, col, el};
use rune_psychoscript::NodeArgs;

use crate::plugin_host::services::shaders::parse_color_filter;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::services::shaders::{
    PLUGIN_SHADERS, build_element_shader, parse_pending, parse_texture_refs, parse_uniform_vec,
    resolve_texture_refs,
};

pub fn node(a: &mut NodeArgs) -> Result<El, String> {
    let children = std::mem::take(&mut a.children);
    let mut out = if children.len() == 1 {
        el().children(children)
    } else {
        col().children(children)
    };

    if let Some(filter_data) = a.data("filter")
        && let Some(matrix) = parse_color_filter(&filter_data)?
    {
        out = out.color_matrix(matrix);
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = a.string("shader");
        return Ok(out);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(shader_id) = a.string("shader").filter(|s| !s.is_empty()).map(str::to_owned) else {
            return Ok(out);
        };
        let plugin = crate::plugin_host::cx::rendering()
            .ok_or("ui.shader draws only while a plugin renders")?;
        let allowed = crate::plugin_host::cx::with_app(|app| {
            rune::Tracked::untracked(&app.plugins)
                .list
                .iter()
                .find(|p| p.manifest.id == *plugin)
                .is_some_and(|p| p.half.allows(opencode_plugin_spec::Capability::Shaders))
        })
        .unwrap_or(false);
        if !allowed {
            return Err(opencode_plugin_runtime::capabilities::denied_error(
                &plugin,
                "ui.shader",
                opencode_plugin_spec::Capability::Shaders,
            ));
        }
        let static_uniforms = a.data("uniforms").as_ref().and_then(parse_uniform_vec);
        let uniform_id = a.string("uniformId").filter(|s| !s.is_empty()).map(str::to_owned);
        let clock = a.flag("clock");
        let pending = a.data("pending").as_ref().map_or(rune::ShaderPending::Unshaded, parse_pending);
        let tex_refs = a.data("textures").as_ref().map_or_else(Vec::new, parse_texture_refs);
        let built = crate::plugin_host::cx::with_app(|app| {
            let textures = resolve_texture_refs(app, &plugin, &tex_refs, true);
            let cell = app.kernel.slots.try_get(&PLUGIN_SHADERS)?;
            let store = cell.borrow();
            build_element_shader(
                &store,
                &plugin,
                &shader_id,
                static_uniforms.as_deref(),
                uniform_id.as_deref(),
                &textures,
                clock,
                pending,
            )
        })
        .flatten();
        if let Some(shader) = built {
            out = out.shader(shader);
        }
        Ok(out)
    }
}