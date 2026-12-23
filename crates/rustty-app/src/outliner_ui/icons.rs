use egui::{Color32, FontId, Painter, Pos2, Rect, TextureHandle, Ui, Vec2};
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

enum Icon {
    Native(Arc<NativeIcon>),
    Text(Arc<egui::Galley>),
}

struct NativeIcon {
    bounds: Rect,
    glyphs: Vec<(TextureHandle, Rect, bool)>,
}

impl Icon {
    fn width(&self) -> f32 {
        match self {
            Self::Native(icon) => icon.bounds.width(),
            Self::Text(text) => text.size().x,
        }
    }
}

pub(super) struct Icons {
    icons: Vec<Icon>,
    pub(super) width: f32,
}

impl Icons {
    pub(super) fn layout(ui: &Ui, text: &str, max_width: f32) -> Self {
        let mut layout = Self {
            icons: Vec::new(),
            width: 0.0,
        };
        if max_width <= 0.0 {
            return layout;
        }
        let text_icon = |text: &str| {
            Icon::Text(ui.painter().layout_no_wrap(
                text.to_owned(),
                FontId::proportional(13.0),
                Color32::PLACEHOLDER,
            ))
        };
        for cluster in text.graphemes(true) {
            let icon = native_icon(ui, cluster).map_or_else(|| text_icon(cluster), Icon::Native);
            if layout.width + icon.width() > max_width {
                let ellipsis = text_icon("…");
                while layout.width + ellipsis.width() > max_width
                    && let Some(last) = layout.icons.pop()
                {
                    layout.width -= last.width();
                }
                if layout.width + ellipsis.width() <= max_width {
                    layout.width += ellipsis.width();
                    layout.icons.push(ellipsis);
                }
                break;
            }
            layout.width += icon.width();
            layout.icons.push(icon);
        }
        layout
    }

    pub(super) fn paint(
        self,
        painter: &Painter,
        mut left: f32,
        center_y: f32,
        foreground: Color32,
    ) {
        for icon in self.icons {
            let width = icon.width();
            match icon {
                Icon::Native(icon) => {
                    let offset =
                        Vec2::new(left - icon.bounds.left(), center_y - icon.bounds.center().y);
                    for (texture, rect, colored) in &icon.glyphs {
                        painter.image(
                            texture.id(),
                            rect.translate(offset),
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            if *colored { Color32::WHITE } else { foreground },
                        );
                    }
                }
                Icon::Text(text) => painter.galley(
                    Pos2::new(left, center_y - text.size().y / 2.0),
                    text,
                    foreground,
                ),
            }
            left += width;
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn native_icon(ui: &Ui, cluster: &str) -> Option<Arc<NativeIcon>> {
    use rustty_font::{BitmapFormat, FontConfig, FontStyle, FontSystem};
    use std::{cell::RefCell, collections::VecDeque};

    if cluster.is_ascii() {
        return None;
    }
    type Cache = VecDeque<((String, u32), Option<Arc<NativeIcon>>)>;
    thread_local! { static FONTS: RefCell<Option<(f32, FontSystem)>> = const { RefCell::new(None) }; }
    let ctx = ui.ctx();
    let scale = ui.pixels_per_point();
    let cache_id = egui::Id::new("outliner-native-icons");
    if let Some(icon) = ctx.data_mut(|data| {
        let cache = data.get_temp_mut_or_default::<Cache>(cache_id);
        let index = cache
            .iter()
            .position(|((text, dpi), _)| text == cluster && *dpi == scale.to_bits())?;
        let entry = cache.remove(index)?;
        let icon = entry.1.clone();
        cache.push_back(entry);
        Some(icon)
    }) {
        return icon;
    }

    let icon = FONTS.with_borrow_mut(|fonts| {
        if fonts.as_ref().is_none_or(|(dpi, _)| *dpi != scale) {
            let family = if cfg!(target_os = "macos") {
                "Apple Color Emoji"
            } else {
                "Segoe UI Emoji"
            };
            *fonts = Some((
                scale,
                FontSystem::new(FontConfig {
                    families: vec![family.into()],
                    size_points: 13.0,
                    scale_factor: scale,
                    ..FontConfig::default()
                })
                .ok()?,
            ));
        }
        let (_, fonts) = fonts.as_mut()?;
        let shapes = fonts.shape(cluster, FontStyle::Regular).ok()?;
        let mut bounds = Rect::NOTHING;
        let mut advance = 0.0_f32;
        let mut glyphs = Vec::new();
        let max_side = ctx.input(|input| input.max_texture_side);
        for glyph in shapes {
            if glyph.glyph == 0 {
                return None;
            }
            advance = advance.max((glyph.x + glyph.advance) / scale);
            let bitmap = fonts.rasterize(&glyph).ok()?;
            let size = [bitmap.width as usize, bitmap.height as usize];
            if size.contains(&0) {
                continue;
            }
            if size[0].max(size[1]) > max_side {
                return None;
            }
            let rect = Rect::from_min_size(
                Pos2::new(
                    (glyph.x + bitmap.bearing_x as f32) / scale,
                    (-glyph.y - bitmap.bearing_y as f32) / scale,
                ),
                Vec2::new(bitmap.width as f32 / scale, bitmap.height as f32 / scale),
            );
            bounds = bounds.union(rect);
            let colored = bitmap.format == BitmapFormat::Rgba;
            let image = if colored {
                egui::ColorImage::from_rgba_premultiplied(size, &bitmap.pixels)
            } else {
                egui::ColorImage::new(
                    size,
                    bitmap
                        .pixels
                        .into_iter()
                        .map(Color32::from_white_alpha)
                        .collect(),
                )
            };
            let texture = ctx.load_texture("Outliner icon", image, egui::TextureOptions::LINEAR);
            glyphs.push((texture, rect, colored));
        }
        if glyphs.is_empty() {
            return None;
        }
        bounds.min.x = bounds.min.x.min(0.0);
        bounds.max.x = bounds.max.x.max(advance);
        Some(Arc::new(NativeIcon { bounds, glyphs }))
    });
    ctx.data_mut(|data| {
        let cache = data.get_temp_mut_or_default::<Cache>(cache_id);
        if cache.len() == 256 {
            cache.pop_front();
        }
        cache.push_back(((cluster.to_owned(), scale.to_bits()), icon.clone()));
    });
    icon
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn native_icon(_: &Ui, _: &str) -> Option<Arc<NativeIcon>> {
    None
}
