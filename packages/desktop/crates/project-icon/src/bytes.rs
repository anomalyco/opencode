//! Export-time approximate heap byte accounting for [`Icons`].

use std::collections::HashSet;
use std::mem::size_of;
use std::sync::{Arc, PoisonError};

use rune::Image;

use super::{AdaptedKey, Finish, Found, Icons, MarkKey, Shown};

impl Icons {
    /// Approximate heap bytes retained by decoded project icons, rasterized tiles, SVG sources,
    /// and lookup tables inside this [`Icons`] cache.
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut seen_images: HashSet<[u8; 32]> = HashSet::new();
        let mut add_image = |img: &Image| -> usize {
            if seen_images.insert(img.id()) { img.decoded_bytes() } else { 0 }
        };
        let mut total = 0usize;

        if let Ok(marks) = self.marks.try_borrow() {
            total = total.saturating_add(
                marks.capacity().saturating_mul(size_of::<MarkKey>() + size_of::<Image>() + 1),
            );
            for (k, img) in marks.iter() {
                total = total.saturating_add(k.0.capacity()).saturating_add(add_image(img));
            }
        }
        if let Ok(lights) = self.lights.try_borrow() {
            total = total.saturating_add(
                lights
                    .capacity()
                    .saturating_mul(size_of::<(Finish, bool, u32, u32)>() + size_of::<Image>() + 1),
            );
            for img in lights.values() {
                total = total.saturating_add(add_image(img));
            }
        }
        if let Ok(adapted) = self.adapted.try_borrow() {
            total = total.saturating_add(
                adapted
                    .capacity()
                    .saturating_mul(size_of::<(AdaptedKey, bool)>() + size_of::<Option<Image>>() + 1),
            );
            for img in adapted.values().flatten() {
                total = total.saturating_add(add_image(img));
            }
        }
        if let Ok(hues) = self.hues.try_borrow() {
            total = total.saturating_add(
                hues.capacity().saturating_mul(size_of::<AdaptedKey>() + size_of::<Option<f32>>() + 1),
            );
        }
        if let Ok(vectors) = self.vectors.try_borrow() {
            total = total.saturating_add(
                vectors.capacity().saturating_mul(size_of::<(u64, u32)>() + size_of::<Image>() + 1),
            );
            for img in vectors.values() {
                total = total.saturating_add(add_image(img));
            }
        }
        if let Ok(unread) = self.unread.try_borrow() {
            total = total.saturating_add(unread.estimated_bytes());
        }
        if let Ok(inner_opt) = self.inner.try_borrow()
            && let Some(inner) = inner_opt.as_ref()
        {
            let found = inner.found.lock().unwrap_or_else(PoisonError::into_inner);
            total = total.saturating_add(
                found.capacity().saturating_mul(size_of::<String>() + size_of::<Found>() + 1),
            );
            for (k, entry) in found.iter() {
                total = total.saturating_add(k.capacity());
                let cached = match entry {
                    Found::Unchecked => None,
                    Found::Checking { cached, .. } | Found::Settled { cached, .. } => cached.as_ref(),
                };
                if let Some((key, shown)) = cached {
                    total = total.saturating_add(key.0.capacity());
                    match shown {
                        Some(Shown::Tile(img, rgba) | Shown::Mark(img, rgba)) => {
                            total = total.saturating_add(add_image(img));
                            if seen_bytes.insert(Arc::as_ptr(rgba) as usize) {
                                total = total.saturating_add(rgba.as_raw().capacity());
                            }
                        }
                        Some(Shown::Vector(svg, _, rgba)) => {
                            if !svg.is_empty() && seen_bytes.insert(Arc::as_ptr(svg).cast::<()>() as usize) {
                                total = total.saturating_add(svg.len());
                            }
                            if seen_bytes.insert(Arc::as_ptr(rgba) as usize) {
                                total = total.saturating_add(rgba.as_raw().capacity());
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        total
    }
}
