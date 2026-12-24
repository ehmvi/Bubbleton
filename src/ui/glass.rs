//! Paints the glass of the bubble faders with one draw call.
//!
//! Each bubble owns a cell of one texture. While it moves, the screen behind it is copied to the
//! cell and the shader bends that picture. Once two frames are the same, the finished bubble is
//! copied back to the cell, and from then on it is an ordinary image: a still and silent bubble
//! costs no copy and no glass.
use super::strip::BUBBLE_R as R;
use super::style::col;
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, pos2, vec2};
use eframe::egui_glow::{CallbackFn, ShaderVersion};
use eframe::glow::{self, HasContext};
use parking_lot::Mutex;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

/// One bubble to paint. Lengths in points.
#[derive(Clone, Debug)]
pub struct Glass {
    pub id: u32,
    pub centre: Pos2,
    /// What the glass may cover and refract.
    pub clip: Rect,
    pub radius: f32,
    /// How much longer than wide.
    pub stretch: f32,
    pub wobble: f32,
    pub heat: f32,
    pub phase: f32,
    pub tint: [u8; 3],
    pub strip: [u8; 3],
    pub light: bool,
    /// Colours mixed into the tint, with their shares.
    pub parts: [([u8; 3], f32); 3],
    /// Changes when anything drawn near the bubble does.
    pub behind: u64,
}

/// Half a cell: room for a stretched bubble and for what its edge pulls in.
const REACH: f32 = 1.9 * R;
/// Cells in one row of the texture.
const COLUMNS: usize = 16;
/// Floats of one vertex.
const STRIDE: usize = 2 + 4 * ATTRIBUTES.len();
const ATTRIBUTES: [&str; 9] = [
    "a_shape", "a_motion", "a_tint", "a_strip", "a_cell", "a_reach", "a_part0", "a_part1", "a_part2",
];

impl Glass {
    /// The shader's view of the bubble: `a_shape`, `a_motion`, `a_tint`, `a_strip` and the parts.
    fn floats(&self) -> [f32; 28] {
        let rgb = |c: [u8; 3]| c.map(|v| f32::from(v) / 255.0);
        let [t, s] = [rgb(self.tint), rgb(self.strip)];
        let mut out = [0.0; 28];
        out[..16].copy_from_slice(&[
            self.centre.x,
            self.centre.y,
            self.radius,
            (self.id as f32 * 1.7) % std::f32::consts::TAU,
            self.stretch.abs(),
            self.wobble,
            self.heat,
            self.phase,
            t[0],
            t[1],
            t[2],
            0.0,
            s[0],
            s[1],
            s[2],
            f32::from(u8::from(self.light)),
        ]);
        for (o, (c, share)) in out[16..].as_chunks_mut::<4>().0.iter_mut().zip(self.parts) {
            o[..3].copy_from_slice(&rgb(c));
            o[3] = share;
        }
        out
    }

    /// Two frames with the same key show the same picture.
    fn key(&self, floats: &[f32; 28], ppp: f32) -> u64 {
        let mut h = DefaultHasher::new();
        let clip = [self.clip.min.x, self.clip.min.y, self.clip.max.x, self.clip.max.y, ppp];
        for f in floats.iter().chain(&clip) {
            f.to_bits().hash(&mut h);
        }
        self.behind.hash(&mut h);
        h.finish()
    }
}

/// Shared with the paint callback, which runs after the frame is laid out.
#[derive(Default)]
pub struct Painter(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    gpu: Option<Gpu>,
    /// The shader does not run here: draw plain discs.
    flat: bool,
}

impl Painter {
    pub fn paint(&self, p: &egui::Painter, frame: Vec<Glass>) {
        if frame.is_empty() {
            return;
        }
        if self.0.lock().flat {
            for g in &frame {
                let p = p.with_clip_rect(p.clip_rect().intersect(g.clip));
                let rim = Stroke::new(1.0, Color32::from_white_alpha(120));
                p.circle(g.centre, g.radius, col(g.tint).gamma_multiply(0.5), rim);
            }
            return;
        }
        let state = self.0.clone();
        let callback = CallbackFn::new(move |info, painter| {
            let mut state = state.lock();
            if state.flat {
                return;
            }
            // Hiding to the tray ends the window and its context: start again in the new one.
            if state.gpu.as_ref().is_none_or(|g| !Arc::ptr_eq(&g.gl, painter.gl())) {
                match Gpu::new(painter.gl()) {
                    Ok(gpu) => state.gpu = Some(gpu),
                    Err(e) => {
                        eprintln!("bubbleton: flat faders, no glass shader: {e}");
                        state.flat = true;
                        return;
                    }
                }
            }
            if let Some(gpu) = &mut state.gpu {
                gpu.paint(&frame, info.screen_size_px, info.pixels_per_point);
            }
        });
        p.add(egui::PaintCallback {
            rect: p.clip_rect(),
            callback: Arc::new(callback),
        });
    }
}

/// A cell of the texture.
struct Slot {
    id: u32,
    key: u64,
    /// The cell holds the finished picture for `key`.
    kept: bool,
    used: bool,
}

struct Gpu {
    gl: Arc<glow::Context>,
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    texture: glow::Texture,
    /// Pixels of one side of a cell, and rows in the texture.
    size: (i32, usize),
    slots: Vec<Slot>,
}

/// Part of the screen in pixels, from the bottom left as OpenGL counts, and its cell.
struct Copy {
    screen: [i32; 2],
    cell: [i32; 2],
    size: [i32; 2],
}

impl Gpu {
    fn new(gl: &Arc<glow::Context>) -> Result<Gpu, String> {
        let version = ShaderVersion::get(gl);
        if !version.is_new_shader_interface() {
            return Err(format!("{version:?} is too old"));
        }
        // SAFETY: egui_glow made this context current for the callback.
        unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, include_str!("glass.vert")),
                (glow::FRAGMENT_SHADER, include_str!("glass.frag")),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, &format!("{}{source}", version.version_declaration()));
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            for (i, name) in ["a_pos"].iter().chain(&ATTRIBUTES).enumerate() {
                gl.bind_attrib_location(program, i as u32, name);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes = |floats: usize| (floats * size_of::<f32>()) as i32;
            for i in 0..=ATTRIBUTES.len() {
                let (n, at) = if i == 0 { (2, 0) } else { (4, 4 * i - 2) };
                gl.enable_vertex_attrib_array(i as u32);
                gl.vertex_attrib_pointer_f32(i as u32, n, glow::FLOAT, false, bytes(STRIDE), bytes(at));
            }
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            Ok(Gpu {
                gl: gl.clone(),
                program,
                vao,
                vbo,
                texture,
                size: (0, 0),
                slots: Vec::new(),
            })
        }
    }

    /// Gives every bubble a cell, and returns their indices. A new texture starts empty.
    fn assign(&mut self, frame: &[Glass], side: i32) -> Vec<usize> {
        if self.size.0 != side {
            self.slots.clear();
        }
        self.slots.iter_mut().for_each(|s| s.used = false);
        let mut at: Vec<Option<usize>> = Vec::with_capacity(frame.len());
        for g in frame {
            let found = self.slots.iter().position(|s| s.id == g.id && !s.used);
            if let Some(k) = found {
                self.slots[k].used = true;
            }
            at.push(found);
        }
        let mut cells = Vec::with_capacity(frame.len());
        for (g, found) in frame.iter().zip(at) {
            let k = found.unwrap_or_else(|| {
                let new = Slot {
                    id: g.id,
                    key: 0,
                    kept: false,
                    used: true,
                };
                if let Some(k) = self.slots.iter().position(|s| !s.used) {
                    self.slots[k] = new;
                    k
                } else {
                    self.slots.push(new);
                    self.slots.len() - 1
                }
            });
            cells.push(k);
        }
        cells
    }

    fn paint(&mut self, frame: &[Glass], screen: [u32; 2], ppp: f32) {
        let side = (2.0 * REACH * ppp).ceil() as i32 + 2;
        let cells = self.assign(frame, side);
        let rows = self.slots.len().div_ceil(COLUMNS);
        let gl = self.gl.clone();
        let [w, h] = screen.map(|v| v as i32);
        // SAFETY: egui_glow made this context current for the callback, and the objects are its own.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            if self.size.0 != side || self.size.1 < rows {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGB8 as i32,
                    side * COLUMNS as i32,
                    side * rows as i32,
                    0,
                    glow::RGB,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                self.size = (side, rows);
                self.slots.iter_mut().for_each(|s| s.kept = false);
            }
            let take = |c: &Copy| {
                gl.copy_tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    c.cell[0],
                    c.cell[1],
                    c.screen[0],
                    c.screen[1],
                    c.size[0],
                    c.size[1],
                );
            };
            let mut vertices: Vec<f32> = Vec::with_capacity(frame.len() * 6 * STRIDE);
            let mut keep = Vec::new();
            for (g, &k) in frame.iter().zip(&cells) {
                let mut floats = g.floats();
                let key = g.key(&floats, ppp);
                let origin = [(k % COLUMNS) as i32 * side, (k / COLUMNS) as i32 * side];
                let Some((copy, reach)) = cell_of(g, origin, side, [w, h], ppp) else {
                    self.slots[k].kept = false;
                    continue;
                };
                let slot = &mut self.slots[k];
                if slot.key != key {
                    (slot.key, slot.kept) = (key, false);
                } else if !slot.kept {
                    keep.push((k, Copy { ..copy }));
                }
                if slot.kept {
                    floats[11] = 1.0;
                } else {
                    take(&copy);
                }
                let shift = [
                    (copy.cell[0] - copy.screen[0]) as f32,
                    (copy.cell[1] - copy.screen[1]) as f32,
                ];
                push_quad(&mut vertices, g, &floats, shift, reach);
            }
            if vertices.is_empty() {
                return;
            }
            gl.viewport(0, 0, w, h);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.program));
            let at = |name| gl.get_uniform_location(self.program, name);
            gl.uniform_2_f32(at("u_screen").as_ref(), w as f32 / ppp, h as f32 / ppp);
            gl.uniform_1_f32(at("u_ppp").as_ref(), ppp);
            gl.uniform_1_f32(at("u_R").as_ref(), R);
            gl.uniform_1_i32(at("u_behind").as_ref(), 0);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let bytes: Vec<u8> = vertices.iter().flat_map(|f| f.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLES, 0, (vertices.len() / STRIDE) as i32);
            for (k, copy) in keep {
                take(&copy);
                self.slots[k].kept = true;
            }
        }
    }
}

/// Which pixels around `g` its cell at `origin` holds, and the same area in points, half a pixel
/// smaller so that the filter never reads the next cell. `None` when nothing is on the screen.
fn cell_of(g: &Glass, origin: [i32; 2], side: i32, [w, h]: [i32; 2], ppp: f32) -> Option<(Copy, Rect)> {
    let left = ((g.centre.x - REACH) * ppp).floor() as i32;
    let top = ((g.centre.y - REACH) * ppp).floor() as i32;
    let px = |v: f32| (v * ppp).round() as i32;
    let x0 = left.max(px(g.clip.min.x)).max(0);
    let y0 = top.max(px(g.clip.min.y)).max(0);
    let x1 = (left + side).min(px(g.clip.max.x)).min(w);
    let y1 = (top + side).min(px(g.clip.max.y)).min(h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let copy = Copy {
        screen: [x0, h - y1],
        cell: origin,
        size: [x1 - x0, y1 - y0],
    };
    let pt = |v: i32, inset: f32| (v as f32 + inset) / ppp;
    let reach = Rect::from_min_max(pos2(pt(x0, 0.5), pt(y0, 0.5)), pos2(pt(x1, -0.5), pt(y1, -0.5)));
    Some((copy, reach))
}

/// Two triangles over the bubble, inside its clip.
fn push_quad(out: &mut Vec<f32>, g: &Glass, floats: &[f32; 28], shift: [f32; 2], reach: Rect) {
    let grow = 1.0 + g.wobble + 0.02 * g.heat;
    let half = vec2(g.radius * grow, g.radius * grow * (1.0 + g.stretch.abs())) + vec2(1.5, 1.5);
    let q = Rect::from_center_size(g.centre, half * 2.0).intersect(g.clip);
    if !q.is_positive() {
        return;
    }
    for c in [
        q.left_top(),
        q.right_top(),
        q.left_bottom(),
        q.left_bottom(),
        q.right_top(),
        q.right_bottom(),
    ] {
        out.extend([c.x, c.y]);
        out.extend(&floats[..16]);
        out.extend([shift[0], shift[1], 0.0, 0.0]);
        out.extend([reach.min.x, reach.min.y, reach.max.x, reach.max.y]);
        out.extend(&floats[16..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glass() -> Glass {
        Glass {
            id: 3,
            centre: pos2(100.3, 200.7),
            clip: Rect::from_min_max(pos2(70.0, 20.0), pos2(130.0, 600.0)),
            radius: R,
            stretch: 0.0,
            wobble: 0.0,
            heat: 0.0,
            phase: 0.0,
            tint: [1, 2, 3],
            strip: [4, 5, 6],
            light: false,
            parts: [([0; 3], 0.0); 3],
            behind: 0,
        }
    }

    #[test]
    fn a_vertex_fills_its_stride() {
        let g = glass();
        let mut v = Vec::new();
        push_quad(&mut v, &g, &g.floats(), [0.0; 2], g.clip);
        assert_eq!(v.len(), 6 * STRIDE);
        // Scrolled out of the strip area: nothing.
        v.clear();
        let out = Glass {
            centre: pos2(300.0, 200.0),
            ..g
        };
        push_quad(&mut v, &out, &out.floats(), [0.0; 2], out.clip);
        assert!(v.is_empty());
    }

    #[test]
    fn the_cell_holds_the_bubble_and_stays_on_the_screen() {
        for ppp in [1.0, 1.25, 1.5, 2.0] {
            let g = glass();
            let side = (2.0 * REACH * ppp).ceil() as i32 + 2;
            let screen = [(1100.0 * ppp) as i32, (760.0 * ppp) as i32];
            let (copy, reach) = cell_of(&g, [side, 0], side, screen, ppp).unwrap();
            assert!(copy.size.iter().all(|s| *s <= side));
            assert!(reach.contains_rect(Rect::from_center_size(g.centre, vec2(2.0 * R, 2.0 * R))));
            // Against the bottom edge the copy is cut, never outside.
            let low = Glass {
                centre: pos2(100.0, 755.0),
                clip: Rect::EVERYTHING,
                ..g
            };
            let (copy, _) = cell_of(&low, [0, 0], side, screen, ppp).unwrap();
            assert_eq!(copy.screen[1], 0);
            assert!(copy.size[1] < side);
        }
        let far = Glass {
            centre: pos2(-500.0, 0.0),
            clip: Rect::EVERYTHING,
            ..glass()
        };
        assert!(cell_of(&far, [0, 0], 70, [1000, 700], 1.0).is_none());
    }

    #[test]
    fn the_picture_is_kept_until_something_changes() {
        let g = glass();
        let key = |g: &Glass| g.key(&g.floats(), 1.0);
        assert_eq!(key(&g), key(&g.clone()));
        let changes: [fn(&mut Glass); 6] = [
            |g| g.behind = 1,
            |g| g.phase = 0.1,
            |g| g.centre.y += 0.1,
            |g| g.tint = [9; 3],
            |g| g.clip.max.x -= 1.0,
            |g| g.parts[2].1 = 0.5,
        ];
        for change in changes {
            let mut other = g.clone();
            change(&mut other);
            assert_ne!(key(&g), key(&other));
        }
        assert_ne!(key(&g), g.key(&g.floats(), 2.0));
    }
}
