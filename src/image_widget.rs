//! High-definition image rendering widget with automatic Terminal Graphic Protocol support
//! (Kitty Graphics Protocol and iTerm2 Inline Protocol) and seamless fallback to 2x2 Unicode Quadrant
//! sub-pixels with Lanczos3 resampling and unsharp masking. Includes interactive Zoom and Pan.
use crate::buffer::{Buffer, ImageRenderMode};
use image::GenericImageView;
use image::imageops::FilterType;
use ratatui::buffer::Buffer as RatatuiBuffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;
use std::io::{self, Cursor, Write};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphicProtocol {
    Kitty,
    ITerm2,
    None,
}

pub fn detect_protocol() -> GraphicProtocol {
    if std::env::var("OW_NO_GRAPHICS").is_ok() {
        return GraphicProtocol::None;
    }
    // Kitty Graphics Protocol: Kitty, Ghostty
    if std::env::var("KITTY_WINDOW_ID").is_ok()
        || std::env::var("GHOSTTY_RESOURCES_DIR").is_ok()
        || std::env::var("TERM")
            .map(|t| t.contains("kitty") || t.contains("ghostty"))
            .unwrap_or(false)
    {
        return GraphicProtocol::Kitty;
    }
    // iTerm2 Inline Protocol: iTerm2, WezTerm, VS Code terminal
    if let Ok(prog) = std::env::var("TERM_PROGRAM") {
        if prog == "iTerm.app" || prog == "WezTerm" || prog == "vscode" {
            return GraphicProtocol::ITerm2;
        }
    }
    if let Ok(term) = std::env::var("LC_TERMINAL") {
        if term.contains("iTerm") {
            return GraphicProtocol::ITerm2;
        }
    }
    if std::env::var("WEZTERM_PANE").is_ok() {
        return GraphicProtocol::ITerm2;
    }
    GraphicProtocol::None
}

fn to_base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn write_graphic_bytes(bytes: &[u8]) {
    let mut stdout = io::stdout().lock();
    if std::env::var("TMUX").is_ok() {
        let mut escaped = Vec::with_capacity(bytes.len() * 2 + 16);
        escaped.extend_from_slice(b"\x1bPtmux;");
        for &b in bytes {
            if b == 0x1b {
                escaped.extend_from_slice(b"\x1b\x1b");
            } else {
                escaped.push(b);
            }
        }
        escaped.extend_from_slice(b"\x1b\\");
        let _ = stdout.write_all(&escaped);
    } else {
        let _ = stdout.write_all(bytes);
    }
    let _ = stdout.flush();
}

pub fn write_graphic_command(cmd: &str) {
    write_graphic_bytes(cmd.as_bytes());
}

pub fn clear_terminal_graphics() {
    write_graphic_command("\x1b_Ga=d,d=a,q=2\x1b\\");
}

pub struct ImageWidget<'a> {
    pub buffer: &'a mut Buffer,
}

impl<'a> ImageWidget<'a> {
    pub fn new(buffer: &'a mut Buffer) -> Self {
        Self { buffer }
    }

    pub fn active_protocol(&self) -> GraphicProtocol {
        match self.buffer.image_render_mode {
            ImageRenderMode::Quadrants => GraphicProtocol::None,
            ImageRenderMode::Graphic => {
                let detected = detect_protocol();
                if detected != GraphicProtocol::None {
                    detected
                } else {
                    GraphicProtocol::Kitty
                }
            }
        }
    }
}

const BG_COLOR: (u8, u8, u8) = (20, 20, 20);

// 16 Unicode quadrant elements corresponding to bitmasks 0b0000 .. 0b1111 (TL, TR, BL, BR)
const QUADRANTS: [char; 16] = [
    ' ', // 0000
    '▗', // 0001 (BR)
    '▖', // 0010 (BL)
    '▄', // 0011 (BL, BR)
    '▝', // 0100 (TR)
    '▐', // 0101 (TR, BR)
    '▞', // 0110 (TR, BL)
    '▟', // 0111 (TR, BL, BR)
    '▘', // 1000 (TL)
    '▚', // 1001 (TL, BR)
    '▌', // 1010 (TL, BL)
    '▙', // 1011 (TL, BL, BR)
    '▀', // 1100 (TL, TR)
    '▜', // 1101 (TL, TR, BR)
    '▛', // 1110 (TL, TR, BL)
    '█', // 1111 (TL, TR, BL, BR)
];

#[inline]
fn blend_channel(fg: u8, bg: u8, a: u32) -> u8 {
    ((fg as u32 * a + bg as u32 * (255 - a)) / 255) as u8
}

#[inline]
fn blend_pixel(p: image::Rgba<u8>) -> (u8, u8, u8) {
    let a = p[3] as u32;
    if a == 255 {
        (p[0], p[1], p[2])
    } else if a == 0 {
        BG_COLOR
    } else {
        (
            blend_channel(p[0], BG_COLOR.0, a),
            blend_channel(p[1], BG_COLOR.1, a),
            blend_channel(p[2], BG_COLOR.2, a),
        )
    }
}

#[inline]
fn sample_pixel(img: &image::DynamicImage, x: u32, y: u32, w: u32, h: u32) -> (u8, u8, u8) {
    if x < w && y < h {
        blend_pixel(img.get_pixel(x, y))
    } else {
        BG_COLOR
    }
}

#[inline]
fn perceptual_color_dist_sq(c1: (u8, u8, u8), c2: (u32, u32, u32)) -> u64 {
    let r1 = c1.0 as i64;
    let g1 = c1.1 as i64;
    let b1 = c1.2 as i64;
    let r2 = c2.0 as i64;
    let g2 = c2.1 as i64;
    let b2 = c2.2 as i64;

    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;

    let r_mean = (r1 + r2) / 2;
    let w_r = 2 + (r_mean >> 8);
    let w_g = 4;
    let w_b = 3;

    (w_r * dr * dr + w_g * dg * dg + w_b * db * db) as u64
}

fn sharpen_downscaled(img: &image::DynamicImage) -> image::DynamicImage {
    let w = img.width();
    let h = img.height();
    if w < 3 || h < 3 {
        return img.clone();
    }
    let orig = img.to_rgba8();
    let mut out = orig.clone();

    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let c = orig.get_pixel(x, y);
            let t = orig.get_pixel(x, y - 1);
            let b = orig.get_pixel(x, y + 1);
            let l = orig.get_pixel(x - 1, y);
            let r = orig.get_pixel(x + 1, y);

            let mut new_p = *c;
            for ch in 0..3 {
                let center = c[ch] as i32;
                let cross = t[ch] as i32 + b[ch] as i32 + l[ch] as i32 + r[ch] as i32;
                let sharp = (center * 5 - cross).clamp(0, 255);
                new_p[ch] = ((center * 11 + sharp * 9) / 20) as u8;
            }
            out.put_pixel(x, y, new_p);
        }
    }
    image::DynamicImage::ImageRgba8(out)
}

impl<'a> Widget for ImageWidget<'a> {
    fn render(self, area: Rect, buf: &mut RatatuiBuffer) {
        let Some(full_img) = &self.buffer.image_data else {
            return;
        };

        if area.width < 4 || area.height < 2 {
            return;
        }

        // 1. Limpa toda a área da janela no frame_buffer com fundo limpo
        // para garantir que nenhum resíduo de texto ou binário de buffers anteriores fique visível
        let clear_style = Style::default().bg(Color::Rgb(BG_COLOR.0, BG_COLOR.1, BG_COLOR.2));
        for y in 0..area.height {
            for x in 0..area.width {
                if let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) {
                    cell.set_symbol(" ").set_style(clear_style);
                }
            }
        }

        let orig_w = full_img.width() as f32;
        let orig_h = full_img.height() as f32;

        if orig_w == 0.0 || orig_h == 0.0 {
            return;
        }

        // 2. Aplica Zoom e Pan se houver zoom ativo (> 1.0)
        let cropped_img = if self.buffer.image_zoom > 1.01 {
            let crop_w = (orig_w / self.buffer.image_zoom).clamp(2.0, orig_w);
            let crop_h = (orig_h / self.buffer.image_zoom).clamp(2.0, orig_h);

            let max_pan_x = ((orig_w - crop_w) / 2.0).max(0.0);
            let max_pan_y = ((orig_h - crop_h) / 2.0).max(0.0);

            let pan_x = (self.buffer.image_pan_x as f32).clamp(-max_pan_x, max_pan_x);
            let pan_y = (self.buffer.image_pan_y as f32).clamp(-max_pan_y, max_pan_y);

            let center_x = (orig_w / 2.0) + pan_x;
            let center_y = (orig_h / 2.0) + pan_y;

            let x0 = (center_x - crop_w / 2.0).max(0.0).round() as u32;
            let y0 = (center_y - crop_h / 2.0).max(0.0).round() as u32;
            let w = (crop_w.round() as u32)
                .min(full_img.width().saturating_sub(x0))
                .max(1);
            let h = (crop_h.round() as u32)
                .min(full_img.height().saturating_sub(y0))
                .max(1);

            full_img.crop_imm(x0, y0, w, h)
        } else {
            full_img.clone()
        };

        let cur_w = cropped_img.width() as f32;
        let cur_h = cropped_img.height() as f32;

        // Limites de colunas e linhas da janela (com margem de 1 célula para respiro)
        let max_cols = area.width.saturating_sub(2).max(2) as f32;
        let max_rows = area.height.saturating_sub(1).max(2) as f32;

        let target_aspect = 2.0 * (cur_w / cur_h);
        let max_q_w = max_cols * 2.0;
        let max_q_h = max_rows * 2.0;

        let (mut quad_w, mut quad_h) = if (max_q_h * target_aspect) <= max_q_w {
            (max_q_h * target_aspect, max_q_h)
        } else {
            (max_q_w, max_q_w / target_aspect)
        };

        if (cur_w * 2.0) < quad_w && (cur_h * 2.0) < quad_h {
            quad_w = (cur_w * 2.0).max(2.0);
            quad_h = (cur_h * 2.0).max(2.0);
        }

        let quad_w = (quad_w.round() as u32).max(2);
        let quad_h = (quad_h.round() as u32).max(2);

        let term_cols = ((quad_w + 1) / 2) as u16;
        let term_rows = ((quad_h + 1) / 2) as u16;

        let offset_x = (area.width.saturating_sub(term_cols)) / 2;
        let offset_y = (area.height.saturating_sub(term_rows)) / 2;

        let protocol = self.active_protocol();
        if protocol != GraphicProtocol::None {
            let current_area = (area.x, area.y, area.width, area.height);
            let needs_send = self.buffer.image_graphic_dirty
                || self.buffer.image_last_rendered_area != current_area;

            if needs_send {
                let max_target_px_w = (term_cols as u32 * 16).min(1920);
                let max_target_px_h = (term_rows as u32 * 32).min(1080);
                let img_to_send = if cropped_img.width() > max_target_px_w
                    || cropped_img.height() > max_target_px_h
                {
                    cropped_img.resize(max_target_px_w, max_target_px_h, FilterType::Lanczos3)
                } else {
                    cropped_img.clone()
                };

                let mut png_bytes = Vec::new();
                let mut cursor = Cursor::new(&mut png_bytes);
                if img_to_send
                    .write_to(&mut cursor, image::ImageFormat::Png)
                    .is_ok()
                {
                    let b64 = to_base64(&png_bytes);
                    let screen_x = area.x + offset_x + 1; // 1-based ANSI
                    let screen_y = area.y + offset_y + 1; // 1-based ANSI

                    clear_terminal_graphics();

                    match protocol {
                        GraphicProtocol::Kitty => {
                            write_graphic_command(&format!("\x1b[{};{}H", screen_y, screen_x));
                            const CHUNK_SIZE: usize = 2048;
                            let total = b64.len();
                            let mut offset = 0;
                            while offset < total {
                                let end = (offset + CHUNK_SIZE).min(total);
                                let chunk = &b64[offset..end];
                                let is_last = end == total;
                                let m = if is_last { 0 } else { 1 };
                                let cmd = if offset == 0 {
                                    format!(
                                        "\x1b_Ga=T,f=100,c={},r={},q=2,m={};{}\x1b\\",
                                        term_cols, term_rows, m, chunk
                                    )
                                } else {
                                    format!("\x1b_Gm={};{}\x1b\\", m, chunk)
                                };
                                write_graphic_command(&cmd);
                                offset = end;
                            }
                        }
                        GraphicProtocol::ITerm2 => {
                            let cmd = format!(
                                "\x1b[{};{}H\x1b]1337;File=inline=1;width={};height={};preserveAspectRatio=1:{}\x07",
                                screen_y, screen_x, term_cols, term_rows, b64
                            );
                            write_graphic_command(&cmd);
                        }
                        GraphicProtocol::None => unreachable!(),
                    }

                    self.buffer.image_graphic_dirty = false;
                    self.buffer.image_last_rendered_area = current_area;
                }
            }
            return;
        }

        // 3. Redimensiona usando Lanczos3 exato e aplica Unsharp Mask
        let downscaled = cropped_img.resize_exact(quad_w, quad_h, FilterType::Lanczos3);
        let scaled_img = if cur_w > quad_w as f32 || cur_h > quad_h as f32 {
            sharpen_downscaled(&downscaled)
        } else {
            downscaled
        };

        // 4. Renderiza os 4 sub-pixels de cada caractere via glifos de Quadrante 2x2
        for row in 0..term_rows {
            let canvas_y = area.y + offset_y + row;
            let img_y0 = (row as u32) * 2;
            let img_y1 = img_y0 + 1;

            for col in 0..term_cols {
                let canvas_x = area.x + offset_x + col;
                let img_x0 = (col as u32) * 2;
                let img_x1 = img_x0 + 1;

                let p = [
                    sample_pixel(&scaled_img, img_x0, img_y0, quad_w, quad_h), // TL
                    sample_pixel(&scaled_img, img_x1, img_y0, quad_w, quad_h), // TR
                    sample_pixel(&scaled_img, img_x0, img_y1, quad_w, quad_h), // BL
                    sample_pixel(&scaled_img, img_x1, img_y1, quad_w, quad_h), // BR
                ];

                let mut best_mask = 0;
                let mut best_error = u64::MAX;
                let mut best_fg = (0u8, 0u8, 0u8);
                let mut best_bg = (0u8, 0u8, 0u8);

                for mask in 0..16usize {
                    let mut fg_r = 0u32;
                    let mut fg_g = 0u32;
                    let mut fg_b = 0u32;
                    let mut fg_count = 0u32;

                    let mut bg_r = 0u32;
                    let mut bg_g = 0u32;
                    let mut bg_b = 0u32;
                    let mut bg_count = 0u32;

                    for i in 0..4 {
                        let (r, g, b) = p[i];
                        if (mask >> (3 - i)) & 1 == 1 {
                            fg_r += r as u32;
                            fg_g += g as u32;
                            fg_b += b as u32;
                            fg_count += 1;
                        } else {
                            bg_r += r as u32;
                            bg_g += g as u32;
                            bg_b += b as u32;
                            bg_count += 1;
                        }
                    }

                    let avg_fg = if fg_count > 0 {
                        (fg_r / fg_count, fg_g / fg_count, fg_b / fg_count)
                    } else {
                        (0, 0, 0)
                    };

                    let avg_bg = if bg_count > 0 {
                        (bg_r / bg_count, bg_g / bg_count, bg_b / bg_count)
                    } else {
                        (0, 0, 0)
                    };

                    let mut error = 0u64;
                    for i in 0..4 {
                        let tr = if (mask >> (3 - i)) & 1 == 1 {
                            avg_fg
                        } else {
                            avg_bg
                        };
                        error += perceptual_color_dist_sq(p[i], tr);
                    }

                    if error < best_error {
                        best_error = error;
                        best_mask = mask;
                        best_fg = (avg_fg.0 as u8, avg_fg.1 as u8, avg_fg.2 as u8);
                        best_bg = (avg_bg.0 as u8, avg_bg.1 as u8, avg_bg.2 as u8);
                    }
                }

                let symbol = QUADRANTS[best_mask];
                let style = Style::default()
                    .fg(Color::Rgb(best_fg.0, best_fg.1, best_fg.2))
                    .bg(Color::Rgb(best_bg.0, best_bg.1, best_bg.2));

                if let Some(cell) = buf.cell_mut((canvas_x, canvas_y)) {
                    let mut s = [0u8; 4];
                    let s_str = symbol.encode_utf8(&mut s);
                    cell.set_symbol(s_str).set_style(style);
                }
            }
        }
    }
}
