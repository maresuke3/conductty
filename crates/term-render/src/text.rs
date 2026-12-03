use std::collections::HashMap;
use std::path::PathBuf;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent, Weight,
};
use smol_str::SmolStr;

use crate::atlas::ShelfAtlas;
use crate::pipeline::{GlyphInstance, TermGlyphPipeline};
use crate::srgb_to_linear;

pub type GlyphStr = SmolStr;

const MAX_GLYPH_CACHE_ENTRIES: usize = 4096;

/// 描画する 1 セル分のテキスト情報
#[derive(Clone, Debug)]
pub struct DrawGlyphCell {
    pub x: f32,
    pub y: f32,
    pub text: GlyphStr,
    pub color: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub is_wide: bool,
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct GlyphCacheKey {
    text: GlyphStr,
    font_size_tenths: u32,
    scale_tenths: u32,
    bold: bool,
    italic: bool,
}

#[derive(Clone)]
struct CachedGlyphPart {
    uv: [f32; 4],
    offset_x: f32,
    offset_y: f32,
    width: f32,
    height: f32,
    is_color: bool,
}

pub struct TermTextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    mono_atlas: ShelfAtlas,
    color_atlas: ShelfAtlas,
    pipeline: TermGlyphPipeline,
    cache: HashMap<GlyphCacheKey, Vec<CachedGlyphPart>>,
    primary_family: Option<String>,
    pending_instances: Vec<GlyphInstance>,
    last_count: u32,
}

impl TermTextRenderer {
    pub fn new(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        families: &[String],
        font_dirs: &[PathBuf],
    ) -> Self {
        let mut font_system = FontSystem::new();
        for dir in font_dirs {
            if dir.is_dir() {
                font_system.db_mut().load_fonts_dir(dir);
            }
        }
        let primary_family = pick_primary_family(&font_system, families);

        let mono_atlas = ShelfAtlas::new(
            device,
            "term_mono_atlas",
            wgpu::TextureFormat::R8Unorm,
            1,
            2048,
            2048,
        );
        let color_atlas = ShelfAtlas::new(
            device,
            "term_color_atlas",
            wgpu::TextureFormat::Rgba8UnormSrgb,
            4,
            2048,
            2048,
        );
        let mut pipeline = TermGlyphPipeline::new(device, target_format);
        pipeline.ensure_bind_group(device, &mono_atlas.view, &color_atlas.view);

        Self {
            font_system,
            swash_cache: SwashCache::new(),
            mono_atlas,
            color_atlas,
            pipeline,
            cache: HashMap::new(),
            primary_family,
            pending_instances: Vec::new(),
            last_count: 0,
        }
    }

    pub fn set_families(&mut self, families: &[String]) {
        let next = pick_primary_family(&self.font_system, families);
        if next != self.primary_family {
            self.primary_family = next;
            self.cache.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_size_points: [f32; 2],
        scale_factor: f32,
        font_size: f32,
        row_h: f32,
        cells: &[DrawGlyphCell],
    ) -> u32 {
        self.pending_instances.clear();
        let scale = scale_factor.max(1.0);
        let font_size_tenths = (font_size * 10.0).round() as u32;
        let scale_tenths = (scale * 10.0).round() as u32;

        for cell in cells {
            let key = GlyphCacheKey {
                text: cell.text.clone(),
                font_size_tenths,
                scale_tenths,
                bold: cell.bold,
                italic: cell.italic,
            };

            if !self.cache.contains_key(&key) {
                if self.cache.len() >= MAX_GLYPH_CACHE_ENTRIES {
                    self.mono_atlas.clear();
                    self.color_atlas.clear();
                    self.cache.clear();
                }
                let parts = self.rasterize_cell(
                    queue,
                    &cell.text,
                    font_size,
                    scale,
                    row_h,
                    cell.bold,
                    cell.italic,
                );
                self.cache.insert(key.clone(), parts);
            }

            if let Some(parts) = self.cache.get(&key) {
                let [r, g, b, a] = cell.color;
                let linear = [
                    srgb_to_linear(r) as f32,
                    srgb_to_linear(g) as f32,
                    srgb_to_linear(b) as f32,
                    a as f32 / 255.0,
                ];
                for part in parts {
                    self.pending_instances.push(GlyphInstance {
                        pos: [cell.x + part.offset_x, cell.y + part.offset_y],
                        size: [part.width, part.height],
                        uv: part.uv,
                        color: linear,
                        is_color: if part.is_color { 1.0 } else { 0.0 },
                        _pad: [0.0; 3],
                    });
                }
            }
        }

        self.pipeline
            .prepare(device, queue, screen_size_points, &self.pending_instances);
        self.last_count = self.pending_instances.len() as u32;
        self.last_count
    }

    pub fn paint(&self, render_pass: &mut wgpu::RenderPass<'_>, count: u32) {
        self.pipeline.paint(render_pass, count);
    }

    pub fn paint_last(&self, render_pass: &mut wgpu::RenderPass<'_>) {
        self.pipeline.paint(render_pass, self.last_count);
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_cell(
        &mut self,
        queue: &wgpu::Queue,
        text: &str,
        font_size: f32,
        scale: f32,
        row_h: f32,
        bold: bool,
        italic: bool,
    ) -> Vec<CachedGlyphPart> {
        let phys_font_size = (font_size * scale).max(4.0);
        let phys_line_height = (row_h * scale).max(phys_font_size);
        let metrics = Metrics::new(phys_font_size, phys_line_height);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);

        let family = match &self.primary_family {
            Some(name) => Family::Name(name.as_str()),
            None => Family::Monospace,
        };
        let attrs = Attrs::new()
            .family(family)
            .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
            .style(if italic { Style::Italic } else { Style::Normal });

        buffer.set_size(None, None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut parts = Vec::new();
        for run in buffer.layout_runs() {
            let line_y = run.line_y;
            for glyph in run.glyphs.iter() {
                let physical = glyph.physical((0.0, line_y), 1.0);
                let Some(image) = self
                    .swash_cache
                    .get_image_uncached(&mut self.font_system, physical.cache_key)
                else {
                    continue;
                };

                let w = image.placement.width;
                let h = image.placement.height;
                if w == 0 || h == 0 {
                    continue;
                }

                let (is_color, uv_opt) = match image.content {
                    SwashContent::Color => {
                        let uv = self
                            .color_atlas
                            .allocate_and_write(queue, w, h, &image.data);
                        if uv.is_none() {
                            self.color_atlas.clear();
                            self.cache.clear();
                            (
                                true,
                                self.color_atlas
                                    .allocate_and_write(queue, w, h, &image.data),
                            )
                        } else {
                            (true, uv)
                        }
                    }
                    SwashContent::Mask => {
                        let uv = self.mono_atlas.allocate_and_write(queue, w, h, &image.data);
                        if uv.is_none() {
                            self.mono_atlas.clear();
                            self.cache.clear();
                            (
                                false,
                                self.mono_atlas.allocate_and_write(queue, w, h, &image.data),
                            )
                        } else {
                            (false, uv)
                        }
                    }
                    SwashContent::SubpixelMask => {
                        // RGB3 バイトから輝度平均で R8 へ変換
                        let mask: Vec<u8> = image
                            .data
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|c| ((c[0] as u16 + c[1] as u16 + c[2] as u16) / 3) as u8)
                            .collect();
                        let uv = self.mono_atlas.allocate_and_write(queue, w, h, &mask);
                        if uv.is_none() {
                            self.mono_atlas.clear();
                            self.cache.clear();
                            (
                                false,
                                self.mono_atlas.allocate_and_write(queue, w, h, &mask),
                            )
                        } else {
                            (false, uv)
                        }
                    }
                };

                let Some(uv) = uv_opt else {
                    continue;
                };

                let offset_x = (physical.x + image.placement.left) as f32 / scale;
                let offset_y = (physical.y - image.placement.top) as f32 / scale;
                parts.push(CachedGlyphPart {
                    uv,
                    offset_x,
                    offset_y,
                    width: w as f32 / scale,
                    height: h as f32 / scale,
                    is_color,
                });
            }
        }
        parts
    }
}

fn pick_primary_family(font_system: &FontSystem, families: &[String]) -> Option<String> {
    for want in families {
        let want_norm = want.replace(' ', "").to_lowercase();
        for face in font_system.db().faces() {
            for (fam, _) in &face.families {
                if fam.replace(' ', "").to_lowercase() == want_norm {
                    return Some(fam.clone());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};

    #[test]
    fn shapes_and_rasterizes_ascii_and_color_emoji() {
        let mut fs = FontSystem::new();
        let mut cache = SwashCache::new();
        let font_size = 36.0_f32;
        let metrics = Metrics::new(font_size, 40.0);
        for sample in ["A", "あ", "🚀", "⚙️"] {
            let mut buf = Buffer::new(&mut fs, metrics);
            buf.set_size(None, None);
            buf.set_text(
                sample,
                &Attrs::new().family(Family::Monospace),
                Shaping::Advanced,
                None,
            );
            buf.shape_until_scroll(&mut fs, false);
            let mut count = 0;
            for run in buf.layout_runs() {
                for g in run.glyphs.iter() {
                    let phys = g.physical((0.0, run.line_y), 1.0);
                    if let Some(img) = cache.get_image_uncached(&mut fs, phys.cache_key) {
                        count += 1;
                        assert!(
                            img.placement.width <= 80 && img.placement.height <= 80,
                            "unexpected glyph size for {sample}: {}x{}",
                            img.placement.width,
                            img.placement.height
                        );
                    }
                }
            }
            assert!(count > 0, "no glyph rasterized for {sample}");
        }
    }
}
