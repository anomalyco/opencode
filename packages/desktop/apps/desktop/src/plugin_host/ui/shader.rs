//! `ui.shader` host node: applies a custom WGSL fragment shader and/or `ColorMatrix` filter to its
//! child subtree. On `wasm32`, children render unshaded while `ColorMatrix` filters still apply.

#![forbid(unsafe_code)]

use opencode_plugin_runtime::capabilities;
use opencode_plugin_spec::Capability;
use rune::{El, col, el};
use rune_psychoscript::NodeArgs;

use crate::plugin_host::cx;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::services::shaders::{
    PLUGIN_SHADERS, build_element_shader, parse_pending, parse_uniform_vec, resolve_textures,
};
use crate::plugin_host::services::shaders::parse_color_filter;

pub fn node(a: &mut NodeArgs) -> Result<El, String> {
    let children = std::mem::take(&mut a.children);
    let mut out = if children.len() == 1 {
        el().children(children)
    } else {
        col().children(children)
    };

    if let Some(filter_data) = a.data("filter")
        && let Some(matrix) = parse_color_filter(&filter_data)
    {
        out = out.color_matrix(matrix);
    }

    let Some(shader_id) = a.string("shader").filter(|s| !s.is_empty()).map(str::to_owned) else {
        return Ok(out);
    };

    let plugin = cx::rendering().ok_or("ui.shader draws only while a plugin renders")?;
    let allowed = cx::with_app(|app| {
        rune::Tracked::untracked(&app.plugins)
            .list
            .iter()
            .find(|p| p.manifest.id == &*plugin)
            .is_some_and(|p| p.half.allows(Capability::Shaders))
    })
    .unwrap_or(false);
    if !allowed {
        return Err(capabilities::denied_error(&plugin, "ui.shader", Capability::Shaders));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let static_uniforms = a.data("uniforms").as_ref().and_then(parse_uniform_vec);
        let uniform_id = a.string("uniformId").filter(|s| !s.is_empty()).map(str::to_owned);
        let clock = a.flag("clock");
        let pending = a.data("pending").as_ref().map_or(rune::ShaderPending::Unshaded, parse_pending);
        let textures_data = a.data("textures");
        let built = cx::with_app(|app| {
            let textures = textures_data
                .as_ref()
                .map_or_else(Vec::new, |d| resolve_textures(app, &plugin, d, true));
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
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = shader_id;
    }

    Ok(out)
}