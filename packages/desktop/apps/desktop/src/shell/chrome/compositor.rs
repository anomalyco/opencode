//! The window's frame: Rune's own, with what the app paints into effect slots at their places in
//! it. Office pages (`office::compositor`) and the new-session Easter egg (`egg::gpu`) each own
//! their marks. A frame with neither on screen is exactly Rune's default frame.

#[cfg(feature = "office")]
use rune::compose::{CpuFrame, DeviceKey};
use rune::compose::Frame;

use crate::App;

#[cfg(feature = "office")]
type OfficeMarkStamp = (u32, (u64, [u32; 2]));

/// One-shot state for yielding from CPU compositing back to Rune's default path when an `egg`
/// slot appears on a CPU frame: keep `supports_cpu()` true during the triggering frame's `settle`
/// pass so `request_redraw()` is observed via `compositor_animating()`, yield `false` once on
/// the following paint so Rune can report `NeedsGpu::Effect`, then return to `IDLE` so a failed
/// GPU recovery never locks out Office CPU rendering.
#[cfg(all(feature = "office", not(target_arch = "wasm32")))]
const EGG_YIELD_IDLE: u8 = 0;
#[cfg(all(feature = "office", not(target_arch = "wasm32")))]
const EGG_YIELD_AFTER_SETTLE: u8 = 1;
#[cfg(all(feature = "office", not(target_arch = "wasm32")))]
const EGG_YIELD_NEXT_PAINT: u8 = 2;

#[cfg(feature = "office")]
#[derive(Clone, Copy, PartialEq)]
struct OfficeEnvStamp {
    device: DeviceKey,
    format: rune::wgpu::TextureFormat,
    srgb_blend: bool,
    clear: [f32; 4],
    theme_gen: u64,
    theme_active: usize,
    raised_contrast: bool,
}

#[cfg(feature = "office")]
#[derive(Clone, Copy, PartialEq)]
struct OfficeCpuEnvStamp {
    srgb_blend: bool,
    clear: [f32; 4],
    theme_gen: u64,
    theme_active: usize,
    raised_contrast: bool,
}

#[cfg(feature = "office")]
#[derive(Clone, Copy, PartialEq)]
enum OfficePassEnv {
    Gpu(OfficeEnvStamp),
    Cpu(OfficeCpuEnvStamp),
}

#[derive(Default)]
pub struct AppCompositor {
    #[cfg(feature = "office")]
    office: crate::office::OfficeCompositor,
    #[cfg(feature = "office")]
    office_marks: Vec<OfficeMarkStamp>,
    #[cfg(feature = "office")]
    office_env: Option<OfficePassEnv>,
    #[cfg(not(target_arch = "wasm32"))]
    egg: crate::egg::gpu::EggGpu,
    #[cfg(not(target_arch = "wasm32"))]
    had_egg: bool,
    #[cfg(all(feature = "office", not(target_arch = "wasm32")))]
    egg_yield: std::sync::atomic::AtomicU8,
    #[cfg(all(feature = "office", not(target_arch = "wasm32")))]
    egg_escalation_tried: bool,
}

impl AppCompositor {
    #[cfg(feature = "office")]
    fn clear_office_marks(&mut self) {
        self.office_marks.clear();
        if self.office_marks.capacity() > 16 {
            self.office_marks.shrink_to(16);
        }
        self.office_env = None;
    }

    #[cfg(feature = "office")]
    fn sync_office_marks(&mut self, f: &Frame<'_, App>, office_active: bool) -> bool {
        if !office_active {
            self.clear_office_marks();
            return false;
        }
        let env = OfficePassEnv::Gpu(OfficeEnvStamp {
            device: f.device_key(),
            format: f.format,
            srgb_blend: f.srgb_blend(),
            clear: f.rt.clear_color(),
            theme_gen: crate::themes::generation(),
            theme_active: crate::themes::active(),
            raised_contrast: crate::themes::raised_contrast(),
        });
        let mut clean = self.office_env == Some(env);
        self.office_env = Some(env);

        let mut next = Vec::with_capacity(self.office_marks.len().max(4));
        for slot in f.effect_slots() {
            if !crate::office::registry::is_mark(slot.mark) {
                clean = false;
                continue;
            }
            let Some(draw) = crate::office::registry::bitmap(slot.mark) else {
                // Pending/unloaded Office mark: never treat as clean.
                clean = false;
                continue;
            };
            let bmp = draw.bitmap();
            let snap = (draw.version(), [bmp.pixel_width, bmp.pixel_height]);
            // Require `slot.mark` to have already been drawn with identical `(version, size)` on
            // the previous frame; newly encountered marks always force one full draw first.
            if clean
                && !self
                    .office_marks
                    .iter()
                    .any(|&(prev_mark, prev_snap)| prev_mark == slot.mark && prev_snap == snap)
            {
                clean = false;
            }
            if !next.iter().any(|&(m, _)| m == slot.mark) {
                next.push((slot.mark, snap));
            }
        }
        if next.is_empty() {
            clean = false;
        }
        self.office_marks = next;
        clean
    }

    #[cfg(feature = "office")]
    fn collect_office_marks_cpu(
        &self,
        f: &CpuFrame<'_, App>,
    ) -> (bool, OfficePassEnv, Vec<OfficeMarkStamp>) {
        let env = OfficePassEnv::Cpu(OfficeCpuEnvStamp {
            srgb_blend: f.srgb_blend(),
            clear: f.clear_color(),
            theme_gen: crate::themes::generation(),
            theme_active: crate::themes::active(),
            raised_contrast: crate::themes::raised_contrast(),
        });
        let mut clean = self.office_env == Some(env);
        let mut next = Vec::with_capacity(self.office_marks.len().max(4));
        for slot in f.effect_slots() {
            if !crate::office::registry::is_mark(slot.mark) {
                clean = false;
                continue;
            }
            let Some(draw) = crate::office::registry::bitmap(slot.mark) else {
                clean = false;
                continue;
            };
            let bmp = draw.bitmap();
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            if !matches!(bmp.pixels, crate::office::registry::BitmapPixels::Rgba(_)) {
                clean = false;
                continue;
            }
            let snap = (draw.version(), [bmp.pixel_width, bmp.pixel_height]);
            if clean
                && !self
                    .office_marks
                    .iter()
                    .any(|&(prev_mark, prev_snap)| prev_mark == slot.mark && prev_snap == snap)
            {
                clean = false;
            }
            if !next.iter().any(|&(m, _)| m == slot.mark) {
                next.push((slot.mark, snap));
            }
        }
        if next.is_empty() {
            clean = false;
        }
        (clean, env, next)
    }
}

impl rune::Compositor<App> for AppCompositor {
    fn draws_own(&self) -> bool {
        #[cfg(feature = "office")]
        if self.office.draws_own() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.egg.draws_own() {
            return true;
        }
        false
    }

    fn partial_frames(&self) -> bool {
        true
    }

    #[cfg(feature = "office")]
    fn supports_cpu(&self) -> bool {
        // Stay on Rune's default CPU-first path while yielding once for an `egg` slot or when no
        // Office document is open, so non-Office frames retain the `hard_needs_gpu_cause()`
        // rescan and `cause_idx` in `rune-host`'s `paint_cpu_buffer`.
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::Ordering;
            if self.egg_yield.load(Ordering::Acquire) != EGG_YIELD_IDLE {
                let prev = match self.egg_yield.fetch_update(
                    Ordering::AcqRel,
                    Ordering::Acquire,
                    |state| match state {
                        EGG_YIELD_AFTER_SETTLE => Some(EGG_YIELD_NEXT_PAINT),
                        EGG_YIELD_NEXT_PAINT => Some(EGG_YIELD_IDLE),
                        _ => None,
                    },
                ) {
                    Ok(s) | Err(s) => s,
                };
                if prev == EGG_YIELD_AFTER_SETTLE {
                    return true;
                }
                if prev == EGG_YIELD_NEXT_PAINT {
                    self.office.release_cpu_consumer();
                    return false;
                }
            }
        }
        if crate::office::registry::has_open() {
            return true;
        }
        self.office.release_cpu_consumer();
        false
    }

    #[cfg(feature = "office")]
    fn render_cpu(&mut self, f: &mut CpuFrame<'_, App>) {
        // `Compositor::render_cpu` cannot return `NeedsGpu::Effect` directly; if an `egg` slot
        // is present on a CPU frame while GPU recovery is still possible, yield once on the next
        // paint (without sticking `supports_cpu()` to `false` if recovery fails).
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::Ordering;
            use crate::egg::EggHost as _;
            let has_egg = f.rt.state.egg().live.is_some()
                && f.effect_slots().any(|slot| crate::egg::gpu::is_mark(slot.mark));
            if !has_egg {
                self.egg_escalation_tried = false;
                if self.egg_yield.load(Ordering::Relaxed) != EGG_YIELD_IDLE {
                    self.egg_yield.store(EGG_YIELD_IDLE, Ordering::Release);
                }
            } else if !self.egg_escalation_tried
                && !f.rt.render_tier().is_some_and(rune::RenderTier::is_cpu)
            {
                self.egg_escalation_tried = true;
                self.egg_yield.store(EGG_YIELD_AFTER_SETTLE, Ordering::Release);
                self.office.release_cpu_consumer();
                self.clear_office_marks();
                f.draw_ui().ok();
                f.request_redraw();
                return;
            } else if self.egg_yield.load(Ordering::Acquire) == EGG_YIELD_AFTER_SETTLE {
                // Preserve the redraw request across a same-frame `degraded = true` retry.
                f.request_redraw();
            }
        }
        if !self.office.prepare_cpu(f) {
            self.clear_office_marks();
            f.draw_ui().ok();
            return;
        }
        let (office_clean, env, next) = self.collect_office_marks_cpu(f);
        if office_clean {
            f.effects_unchanged();
        }
        let pages = &self.office;
        let painted = f.draw_ui_with(&mut |site| {
            pages.draw_cpu(site);
        });
        self.office.finish_cpu();
        // Commit stamps only after a successful CPU paint so a `NeedsGpu` retry with
        // `degraded = true` in the same frame cannot mark a newly arrived bitmap as unchanged.
        if painted.is_ok() {
            self.office_env = Some(env);
            self.office_marks = next;
        }
    }

    fn release_gpu(&mut self) {
        *self = Self::default();
    }

    fn render(&mut self, f: &mut Frame<'_, App>) {
        #[cfg(all(feature = "office", not(target_arch = "wasm32")))]
        {
            self.egg_escalation_tried = false;
            if self.egg_yield.load(std::sync::atomic::Ordering::Relaxed) != EGG_YIELD_IDLE {
                self.egg_yield.store(EGG_YIELD_IDLE, std::sync::atomic::Ordering::Release);
            }
        }
        #[cfg(any(feature = "office", not(target_arch = "wasm32")))]
        {
            #[cfg(feature = "office")]
            let office = self.office.prepare(f);
            #[cfg(not(feature = "office"))]
            let office = false;
            #[cfg(feature = "office")]
            let office_clean = self.sync_office_marks(f, office);
            #[cfg(not(feature = "office"))]
            let office_clean = false;

            #[cfg(not(target_arch = "wasm32"))]
            let (egg, egg_blocking) = {
                use crate::egg::EggHost as _;
                let drew = self.egg.prepare(f);
                let live_active = drew || f.rt.state.egg().live.is_some();
                let blocking = live_active || self.had_egg;
                self.had_egg = live_active;
                (drew, blocking)
            };
            #[cfg(target_arch = "wasm32")]
            let (egg, egg_blocking) = (false, false);

            if !office && !egg {
                return f.draw_ui();
            }
            if office_clean && !egg_blocking {
                f.effects_unchanged();
            }
            let clear = f.rt.clear_color();
            let caches_before = f.rt.text.atlas.resident_caches.len();
            f.prepare_ui();
            if f.rt.text.atlas.resident_caches.len() < caches_before {
                f.rt.invalidate();
            }
            let (queue, device) = (f.queue, f.device);
            #[cfg(feature = "office")]
            let pages = &mut self.office;
            #[cfg(not(target_arch = "wasm32"))]
            let egg = &mut self.egg;
            f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
                #[cfg(not(target_arch = "wasm32"))]
                if crate::egg::gpu::is_mark(site.mark) {
                    egg.draw(pass, site, queue, device);
                    #[cfg(feature = "office")]
                    return;
                }
                #[cfg(feature = "office")]
                pages.draw(pass, site, queue, device);
            });
        }
        #[cfg(all(not(feature = "office"), target_arch = "wasm32"))]
        f.draw_ui();
    }

    fn animating(&self) -> bool {
        #[cfg(feature = "office")]
        if self.office.animating() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.egg.animating() {
            return true;
        }
        false
    }
}