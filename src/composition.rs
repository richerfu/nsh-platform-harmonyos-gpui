//! Premultiplied RGBA intermediate for filters and isolated blend groups.
use image::RgbaImage;
use nsh_core::{BlendMode, Filter};
use tiny_skia as sk;

pub(crate) struct Layer(RgbaImage);
impl Layer {
    pub(crate) fn from_bgra(w: u32, h: u32, mut pixels: Vec<u8>) -> Option<Self> {
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        RgbaImage::from_raw(w, h, pixels).map(Self)
    }

    pub(crate) fn mask(&mut self, sample: impl Fn(u32, u32) -> f32) {
        for (x, y, p) in self.0.enumerate_pixels_mut() {
            let coverage = sample(x, y).clamp(0., 1.);
            for v in &mut p.0 {
                *v = (*v as f32 * coverage).round() as u8;
            }
        }
    }

    pub(crate) fn matrix(&mut self, m: &[f32; 20]) {
        for p in self.0.pixels_mut() {
            let a = f32::from(p[3]);
            if a == 0. {
                continue;
            }
            let [r, g, b, _] = p.0.map(|v| f32::from(v) / a);
            let eval = |row: usize| {
                let c = &m[row * 5..];
                (c[0] * r + c[1] * g + c[2] * b + c[3] * (a / 255.) + c[4]).clamp(0., 1.)
            };
            let alpha = eval(3) * 255.;
            p.0 = [eval(0), eval(1), eval(2), 1.].map(|v| (v * alpha).round() as u8);
        }
    }

    pub(crate) fn filters(&mut self, filters: &[Filter], scale: f32) {
        for f in filters {
            match f {
                Filter::Blur(radius) if radius.0 > 0. => {
                    self.0 = image::imageops::fast_blur(&self.0, (radius.0 * scale).min(256.));
                }
                Filter::DropShadow {
                    offset_x,
                    offset_y,
                    blur,
                    color,
                } => {
                    let (w, h) = self.0.dimensions();
                    let (dx, dy) = (
                        (offset_x.0 * scale).round() as i64,
                        (offset_y.0 * scale).round() as i64,
                    );
                    let (r, g, b, a) = color.to_f64();
                    let mut shadow = Self(RgbaImage::from_fn(w, h, |x, y| {
                        let alpha = self
                            .0
                            .get_pixel_checked(
                                (i64::from(x) - dx) as u32,
                                (i64::from(y) - dy) as u32,
                            )
                            .map_or(0., |p| f64::from(p[3]) * a);
                        image::Rgba([r, g, b, 1.].map(|v| (v * alpha).round() as u8))
                    }));
                    shadow.filters(&[Filter::Blur(*blur)], scale);
                    shadow.over(self, BlendMode::Normal);
                    *self = shadow;
                }
                _ => {
                    if let Some(m) = f.color_matrix() {
                        self.matrix(&m);
                    }
                }
            }
        }
    }

    pub(crate) fn over(&mut self, src: &Self, mode: BlendMode) {
        use BlendMode as B;
        use sk::BlendMode as S;
        let blend_mode = match mode {
            B::Multiply => S::Multiply,
            B::Screen => S::Screen,
            B::Overlay => S::Overlay,
            B::Darken => S::Darken,
            B::Lighten => S::Lighten,
            B::ColorDodge => S::ColorDodge,
            B::ColorBurn => S::ColorBurn,
            B::HardLight => S::HardLight,
            B::SoftLight => S::SoftLight,
            B::Difference => S::Difference,
            B::Exclusion => S::Exclusion,
            B::Hue => S::Hue,
            B::Saturation => S::Saturation,
            B::Color => S::Color,
            B::Luminosity => S::Luminosity,
            B::PlusLighter => S::Plus,
            B::PlusDarker => {
                for (dst, src) in self.0.pixels_mut().zip(src.0.pixels()) {
                    let a = u32::from(dst[3]);
                    let b = u32::from(src[3]);
                    for i in 0..3 {
                        let x = u32::from(dst[i]);
                        let y = u32::from(src[i]);
                        let mix = (x * b + y * a).saturating_sub(a * b);
                        dst[i] = ((x * (255 - b) + y * (255 - a) + mix + 127) / 255) as u8;
                    }
                    dst[3] = (a + b - (a * b + 127) / 255) as u8;
                }
                return;
            }
            _ => S::SourceOver,
        };
        let (w, h) = self.0.dimensions();
        let Some(mut dst) = sk::PixmapMut::from_bytes(&mut self.0, w, h) else {
            return;
        };
        let Some(fg) = sk::PixmapRef::from_bytes(&src.0, w, h) else {
            return;
        };
        dst.draw_pixmap(
            0,
            0,
            fg,
            &sk::PixmapPaint {
                blend_mode,
                ..Default::default()
            },
            sk::Transform::identity(),
            None,
        );
    }

    pub(crate) fn straight_bgra(mut self, opacity: f32) -> RgbaImage {
        for p in self.0.pixels_mut() {
            let [r, g, b, a] = p.0;
            let straight = |v: u8| {
                ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a.max(1))).min(255) as u8
            };
            p.0 = [
                straight(b),
                straight(g),
                straight(r),
                (a as f32 * opacity).round() as u8,
            ];
        }
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masked_pixels_keep_straight_color() {
        let mut layer = Layer::from_bgra(2, 1, vec![0, 0, 255, 255, 0, 255, 0, 255]).unwrap();
        layer.mask(|x, _| if x == 0 { 0.5 } else { 0. });
        assert_eq!(
            layer.straight_bgra(0.5).as_raw(),
            &[0, 0, 255, 64, 0, 0, 0, 0]
        );
    }
    #[test]
    fn blend_and_filter_order() {
        let mut bg = Layer::from_bgra(1, 1, vec![128, 255, 128, 255]).unwrap();
        let fg = Layer::from_bgra(1, 1, vec![255, 128, 128, 255]).unwrap();
        bg.over(&fg, BlendMode::Multiply);
        bg.filters(&[Filter::Brightness(0.5), Filter::Invert(1.)], 1.);
        assert_eq!(bg.straight_bgra(1.).as_raw(), &[191, 191, 223, 255]);
    }
    #[test]
    fn blur_spreads_alpha_without_dark_edges() {
        let mut layer = Layer::from_bgra(9, 9, vec![0; 9 * 9 * 4]).unwrap();
        layer.0.put_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        layer.filters(&[Filter::Blur(nsh_core::Points(1.5))], 1.);
        let image = layer.straight_bgra(1.);
        let p = image.get_pixel(4, 3);
        assert!(p[3] > 0 && p[3] < 255 && p[2] == 255);
    }
}
