use crate::diagnostics::{DiagnosticCategory, PageDiagnostics};
use crate::document::{PdfDocument, Rect};
use crate::filters::decode_stream;
use crate::object::{PdfDict, PdfObject};
use tiny_skia::{
    BlendMode, FilterQuality, Mask, Pixmap, PixmapPaint, PremultipliedColorU8, Transform,
};

#[derive(Clone, Debug)]
pub enum PdfFunction {
    Exponential {
        domain: [f32; 2],
        c0: Vec<f32>,
        c1: Vec<f32>,
        n: f32,
    },
    Stitching {
        domain: [f32; 2],
        functions: Vec<PdfFunction>,
        bounds: Vec<f32>,
        encode: Vec<[f32; 2]>,
    },
    Sampled {
        domain: [f32; 2],
        range: Vec<[f32; 2]>,
        size: usize,
        bits_per_sample: usize,
        encode: [f32; 2],
        decode: Vec<[f32; 2]>,
        samples: Vec<f32>,
    },
}

impl PdfFunction {
    pub fn parse(doc: &PdfDocument, obj: &PdfObject) -> Option<Self> {
        let resolved = doc.resolve(obj).ok()?;
        let dict = resolved.as_dict()?;
        let func_type = dict.get("FunctionType").and_then(PdfObject::as_i64)?;
        let domain = read_pair(doc, dict.get("Domain"), [0.0, 1.0]);

        match func_type {
            2 => {
                let c0 = read_f32_vec(doc, dict.get("C0")).unwrap_or_else(|| vec![0.0]);
                let c1 = read_f32_vec(doc, dict.get("C1")).unwrap_or_else(|| vec![1.0]);
                let n = dict
                    .get("N")
                    .and_then(|o| doc.resolve(o).ok())
                    .and_then(|o| o.as_f64())
                    .unwrap_or(1.0) as f32;
                Some(PdfFunction::Exponential { domain, c0, c1, n })
            }
            3 => {
                let fn_arr = dict
                    .get("Functions")
                    .and_then(|o| doc.resolve(o).ok())
                    .and_then(|o| o.as_array().map(|a| a.to_vec()))?;
                let mut functions = Vec::with_capacity(fn_arr.len());
                for fobj in &fn_arr {
                    functions.push(PdfFunction::parse(doc, fobj)?);
                }
                let bounds = read_f32_vec(doc, dict.get("Bounds")).unwrap_or_default();
                let enc_raw = read_f32_vec(doc, dict.get("Encode")).unwrap_or_default();
                let mut encode = Vec::with_capacity(functions.len());
                for i in 0..functions.len() {
                    let e0 = enc_raw.get(i * 2).copied().unwrap_or(0.0);
                    let e1 = enc_raw.get(i * 2 + 1).copied().unwrap_or(1.0);
                    encode.push([e0, e1]);
                }
                Some(PdfFunction::Stitching {
                    domain,
                    functions,
                    bounds,
                    encode,
                })
            }
            0 => {
                let stream = resolved.as_stream()?;
                let raw_bytes = decode_stream(stream).ok()?;
                let size_vec = read_f32_vec(doc, dict.get("Size"))?;
                if size_vec.len() != 1 {
                    return None;
                }
                let size = (size_vec[0] as usize).max(1);
                let bps = dict
                    .get("BitsPerSample")
                    .and_then(PdfObject::as_i64)
                    .unwrap_or(8) as usize;
                let range_raw = read_f32_vec(doc, dict.get("Range"))?;
                let num_out = range_raw.len() / 2;
                if num_out == 0 {
                    return None;
                }
                let mut range = Vec::with_capacity(num_out);
                for i in 0..num_out {
                    range.push([range_raw[i * 2], range_raw[i * 2 + 1]]);
                }
                let encode = read_pair(doc, dict.get("Encode"), [0.0, (size - 1) as f32]);
                let dec_raw = read_f32_vec(doc, dict.get("Decode"));
                let mut decode = Vec::with_capacity(num_out);
                for (i, r) in range.iter().enumerate() {
                    let d0 = dec_raw
                        .as_ref()
                        .and_then(|v| v.get(i * 2).copied())
                        .unwrap_or(r[0]);
                    let d1 = dec_raw
                        .as_ref()
                        .and_then(|v| v.get(i * 2 + 1).copied())
                        .unwrap_or(r[1]);
                    decode.push([d0, d1]);
                }

                let total_samples = size * num_out;
                let max_val = ((1u64 << bps.min(32)) - 1) as f32;
                let mut samples = Vec::with_capacity(total_samples);
                let mut bit_pos = 0usize;
                for _ in 0..total_samples {
                    let q = read_bits(&raw_bytes, bit_pos, bps) as f32;
                    bit_pos += bps;
                    samples.push(if max_val > 0.0 { q / max_val } else { 0.0 });
                }

                Some(PdfFunction::Sampled {
                    domain,
                    range,
                    size,
                    bits_per_sample: bps,
                    encode,
                    decode,
                    samples,
                })
            }
            _ => None,
        }
    }

    pub fn eval(&self, x: f32) -> Vec<f32> {
        match self {
            PdfFunction::Exponential { domain, c0, c1, n } => {
                let t = x.clamp(domain[0], domain[1]);
                let denom = (domain[1] - domain[0]).max(1e-6);
                let u = ((t - domain[0]) / denom).clamp(0.0, 1.0);
                let pow = u.powf(*n);
                let len = c0.len().max(c1.len());
                (0..len)
                    .map(|i| {
                        let a = c0.get(i).copied().unwrap_or(0.0);
                        let b = c1.get(i).copied().unwrap_or(1.0);
                        a + pow * (b - a)
                    })
                    .collect()
            }
            PdfFunction::Stitching {
                domain,
                functions,
                bounds,
                encode,
            } => {
                if functions.is_empty() {
                    return Vec::new();
                }
                let x = x.clamp(domain[0], domain[1]);
                let mut idx = 0usize;
                for &b in bounds {
                    if x >= b {
                        idx += 1;
                    } else {
                        break;
                    }
                }
                idx = idx.min(functions.len() - 1);
                let lo = if idx == 0 {
                    domain[0]
                } else {
                    bounds.get(idx - 1).copied().unwrap_or(domain[0])
                };
                let hi = if idx + 1 >= functions.len() {
                    domain[1]
                } else {
                    bounds.get(idx).copied().unwrap_or(domain[1])
                };
                let [e0, e1] = encode.get(idx).copied().unwrap_or([0.0, 1.0]);
                let denom = (hi - lo).max(1e-6);
                let t = e0 + ((x - lo) / denom) * (e1 - e0);
                functions[idx].eval(t)
            }
            PdfFunction::Sampled {
                domain,
                range,
                size,
                bits_per_sample: _,
                encode,
                decode,
                samples,
            } => {
                let x = x.clamp(domain[0], domain[1]);
                let denom = (domain[1] - domain[0]).max(1e-6);
                let e = encode[0] + ((x - domain[0]) / denom) * (encode[1] - encode[0]);
                let e = e.clamp(0.0, (*size - 1) as f32);
                let i0 = e.floor() as usize;
                let i1 = (i0 + 1).min(*size - 1);
                let frac = e - i0 as f32;
                let num_out = range.len();
                (0..num_out)
                    .map(|c| {
                        let s0 = samples.get(i0 * num_out + c).copied().unwrap_or(0.0);
                        let s1 = samples.get(i1 * num_out + c).copied().unwrap_or(s0);
                        let norm = s0 + frac * (s1 - s0);
                        let [d0, d1] = decode[c];
                        let val = d0 + norm * (d1 - d0);
                        val.clamp(range[c][0], range[c][1])
                    })
                    .collect()
            }
        }
    }
}

fn read_bits(data: &[u8], start_bit: usize, count: usize) -> u32 {
    let mut val = 0u32;
    for b in 0..count {
        let bit_idx = start_bit + b;
        let byte = data.get(bit_idx / 8).copied().unwrap_or(0);
        let bit = (byte >> (7 - (bit_idx % 8))) & 1;
        val = (val << 1) | bit as u32;
    }
    val
}

#[derive(Copy, Clone, Debug)]
enum ShadingCs {
    Gray,
    Rgb,
    Cmyk,
}

impl ShadingCs {
    fn from_doc(doc: &PdfDocument, obj: Option<&PdfObject>) -> Self {
        let Some(raw) = obj else {
            return ShadingCs::Rgb;
        };
        let Ok(resolved) = doc.resolve(raw) else {
            return ShadingCs::Rgb;
        };
        match resolved {
            PdfObject::Name(n) => match n.as_str() {
                "DeviceGray" | "CalGray" => ShadingCs::Gray,
                "DeviceCMYK" => ShadingCs::Cmyk,
                _ => ShadingCs::Rgb,
            },
            PdfObject::Array(arr) => match arr.first().and_then(PdfObject::as_name) {
                Some("ICCBased") => {
                    let n = arr
                        .get(1)
                        .and_then(|o| doc.resolve(o).ok())
                        .and_then(|o| o.as_stream()?.dict.get("N").and_then(PdfObject::as_i64))
                        .unwrap_or(3);
                    match n {
                        1 => ShadingCs::Gray,
                        4 => ShadingCs::Cmyk,
                        _ => ShadingCs::Rgb,
                    }
                }
                Some("CalGray") => ShadingCs::Gray,
                _ => ShadingCs::Rgb,
            },
            _ => ShadingCs::Rgb,
        }
    }

    fn to_rgba(self, comps: &[f32]) -> [u8; 4] {
        let (r, g, b) = match self {
            ShadingCs::Gray => {
                let v = comps.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
                (v, v, v)
            }
            ShadingCs::Rgb => (
                comps.first().copied().unwrap_or(0.0).clamp(0.0, 1.0),
                comps.get(1).copied().unwrap_or(0.0).clamp(0.0, 1.0),
                comps.get(2).copied().unwrap_or(0.0).clamp(0.0, 1.0),
            ),
            ShadingCs::Cmyk => {
                let c = comps.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
                let m = comps.get(1).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                let y = comps.get(2).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                let k = comps.get(3).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                ((1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k))
            }
        };
        [
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
            255,
        ]
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_shading(
    doc: &PdfDocument,
    shading_dict: &PdfDict,
    shading_to_device: Transform,
    pixmap: &mut Pixmap,
    mask: Option<&Mask>,
    opacity: f32,
    blend_mode: BlendMode,
    diag: &mut PageDiagnostics,
) {
    let sh_type = shading_dict
        .get("ShadingType")
        .and_then(PdfObject::as_i64)
        .unwrap_or(0);
    if !matches!(sh_type, 2 | 3) {
        diag.record_unsupported(DiagnosticCategory::Other, format!("ShadingType:{sh_type}"));
        return;
    }

    let Some(inv) = shading_to_device.invert() else {
        return;
    };
    let Some(coords) = read_f32_vec(doc, shading_dict.get("Coords")) else {
        return;
    };
    let Some(func_obj) = shading_dict.get("Function") else {
        return;
    };
    let Some(func) = PdfFunction::parse(doc, func_obj) else {
        diag.record_unsupported(DiagnosticCategory::Other, "ShadingFunction");
        return;
    };

    let cs = ShadingCs::from_doc(doc, shading_dict.get("ColorSpace"));
    let domain = read_pair(doc, shading_dict.get("Domain"), [0.0, 1.0]);
    let extend = shading_dict
        .get("Extend")
        .and_then(|o| doc.resolve(o).ok())
        .and_then(|o| {
            let a = o.as_array()?;
            let e0 = matches!(a.first(), Some(PdfObject::Bool(true)));
            let e1 = matches!(a.get(1), Some(PdfObject::Bool(true)));
            Some([e0, e1])
        })
        .unwrap_or([false, false]);
    let bbox = shading_dict
        .get("BBox")
        .and_then(|o| doc.resolve(o).ok())
        .and_then(|o| Rect::from_objects(o.as_array()?));

    let w = pixmap.width();
    let h = pixmap.height();
    let Some(mut tmp) = Pixmap::new(w, h) else {
        return;
    };

    let dst = tmp.pixels_mut();
    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let mut pt = tiny_skia::Point::from_xy(px, py);
            inv.map_point(&mut pt);

            if let Some(bb) = bbox
                && (pt.x < bb.x0 || pt.x > bb.x1 || pt.y < bb.y0 || pt.y > bb.y1)
            {
                continue;
            }

            let t_opt = match sh_type {
                2 if coords.len() >= 4 => eval_axial(pt.x, pt.y, &coords, domain, extend),
                3 if coords.len() >= 6 => eval_radial(pt.x, pt.y, &coords, domain, extend),
                _ => None,
            };

            if let Some(t) = t_opt {
                let comps = func.eval(t);
                let [r, g, b, a] = cs.to_rgba(&comps);
                if let Some(pm) = PremultipliedColorU8::from_rgba(r, g, b, a) {
                    dst[(y * w + x) as usize] = pm;
                }
            }
        }
    }

    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        blend_mode,
        quality: FilterQuality::Nearest,
    };
    pixmap.draw_pixmap(0, 0, tmp.as_ref(), &paint, Transform::identity(), mask);
}

fn eval_axial(x: f32, y: f32, coords: &[f32], domain: [f32; 2], extend: [bool; 2]) -> Option<f32> {
    let (x0, y0, x1, y1) = (coords[0], coords[1], coords[2], coords[3]);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let denom = dx * dx + dy * dy;
    if denom < 1e-8 {
        return None;
    }
    let u = ((x - x0) * dx + (y - y0) * dy) / denom;
    let u_clamped = if u < 0.0 {
        if extend[0] { 0.0 } else { return None }
    } else if u > 1.0 {
        if extend[1] { 1.0 } else { return None }
    } else {
        u
    };
    Some(domain[0] + u_clamped * (domain[1] - domain[0]))
}

fn eval_radial(x: f32, y: f32, coords: &[f32], domain: [f32; 2], extend: [bool; 2]) -> Option<f32> {
    let (x0, y0, r0) = (coords[0], coords[1], coords[2]);
    let (x1, y1, r1) = (coords[3], coords[4], coords[5]);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let dr = r1 - r0;
    let px = x - x0;
    let py = y - y0;

    let a = dx * dx + dy * dy - dr * dr;
    let b = -2.0 * (px * dx + py * dy + r0 * dr);
    let c = px * px + py * py - r0 * r0;

    let pick = |s: f32| -> Option<f32> {
        let r = r0 + s * dr;
        if r < 0.0 {
            return None;
        }
        if s < 0.0 {
            if extend[0] { Some(0.0) } else { None }
        } else if s > 1.0 {
            if extend[1] { Some(1.0) } else { None }
        } else {
            Some(s)
        }
    };

    let s = if a.abs() < 1e-6 {
        if b.abs() < 1e-6 {
            return None;
        }
        pick(-c / b)?
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            return None;
        }
        let sqrt_d = disc.sqrt();
        let s1 = (-b + sqrt_d) / (2.0 * a);
        let s2 = (-b - sqrt_d) / (2.0 * a);
        let (hi, lo) = if s1 >= s2 { (s1, s2) } else { (s2, s1) };
        pick(hi).or_else(|| pick(lo))?
    };

    Some(domain[0] + s * (domain[1] - domain[0]))
}

fn read_f32_vec(doc: &PdfDocument, obj: Option<&PdfObject>) -> Option<Vec<f32>> {
    let resolved = doc.resolve(obj?).ok()?;
    let arr = resolved.as_array()?;
    Some(
        arr.iter()
            .filter_map(PdfObject::as_f64)
            .map(|v| v as f32)
            .collect(),
    )
}

fn read_pair(doc: &PdfDocument, obj: Option<&PdfObject>, default: [f32; 2]) -> [f32; 2] {
    if let Some(v) = read_f32_vec(doc, obj)
        && v.len() >= 2
    {
        [v[0], v[1]]
    } else {
        default
    }
}
