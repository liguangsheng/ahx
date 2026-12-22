//! 颜色换算：sRGB 与 OKLab、OKLCH、OKHSL 互转，以及主题文件里的颜色写法。
//!
//! OKHSL 的饱和度相对当前色相和亮度下 sRGB 能达到的最大值，同一数值在各色相上观感接近。
//! 移植自 Björn Ottosson 的参考实现（<https://bottosson.github.io/posts/colorpicker/>，
//! Copyright (c) 2021 Björn Ottosson，MIT 许可），系数与 Pi 的 `oklab.js` 相同。

use std::f64::consts::PI;

type Vec3 = [f64; 3];
type Matrix = [Vec3; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgb {
    pub(crate) r: u8,
    pub(crate) g: u8,
    pub(crate) b: u8,
}

/// 色相为角度，其余为 0–1。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Okhsl {
    pub(crate) h: f64,
    pub(crate) s: f64,
    pub(crate) l: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Oklch {
    pub(crate) l: f64,
    pub(crate) c: f64,
    pub(crate) h: f64,
}

const LINEAR_SRGB_TO_LMS: Matrix = [
    [0.4122214694707629, 0.5363325372617349, 0.0514459932675022],
    [0.2119034958178251, 0.6806995506452344, 0.1073969535369405],
    [0.0883024591900564, 0.2817188391361215, 0.6299787016738222],
];
const LMS_TO_LAB: Matrix = [
    [0.210454268309314, 0.793617774702305, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const LAB_TO_LMS: Matrix = [
    [1.0, 0.3963377773761749, 0.2158037573099136],
    [1.0, -0.1055613458156586, -0.0638541728258133],
    [1.0, -0.0894841775298119, -1.2914855480194092],
];
const LMS_TO_LINEAR_SRGB: Matrix = [
    [4.076741636075958, -3.307711539258063, 0.2309699031821043],
    [-1.2684379732850315, 2.609757349287688, -0.341319376002657],
    [-0.0041960761386756, -0.7034186179359362, 1.7076146940746117],
];

/// 每个 sRGB 通道：最先溢出的 (a, b) 半平面，以及该处最大饱和度的多项式近似。
const SATURATION_FIT: [([f64; 2], [f64; 5]); 3] = [
    (
        [-1.8817031, -0.80936501],
        [1.19086277, 1.76576728, 0.59662641, 0.75515197, 0.56771245],
    ),
    (
        [1.8144408, -1.19445267],
        [0.73956515, -0.45954404, 0.08285427, 0.12541073, -0.14503204],
    ),
    (
        [0.13110758, 1.81333971],
        [1.35733652, -0.00915799, -1.1513021, -0.50559606, 0.00692167],
    ),
];

const K1: f64 = 0.206;
const K2: f64 = 0.03;
const K3: f64 = (1.0 + K1) / (1.0 + K2);

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn multiply(matrix: &Matrix, vector: Vec3) -> Vec3 {
    matrix.map(|row| dot(row, vector))
}

/// OKLab 亮度换成 OKHSL 亮度。
pub(crate) fn okhsl_lightness(oklab: f64) -> f64 {
    let x = K3 * oklab - K1;
    0.5 * (x + (x * x + 4.0 * K2 * K3 * oklab).sqrt())
}

fn oklab_lightness(okhsl: f64) -> f64 {
    (okhsl * okhsl + K1 * okhsl) / (K3 * (okhsl + K2))
}

fn encode(linear: f64) -> f64 {
    if linear > 0.0031308 {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    } else {
        12.92 * linear
    }
}

fn decode(channel: f64) -> f64 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn lab_to_linear(lab: Vec3) -> Vec3 {
    multiply(
        &LMS_TO_LINEAR_SRGB,
        multiply(&LAB_TO_LMS, lab).map(|value| value.powi(3)),
    )
}

fn linear_to_rgb(linear: Vec3) -> Rgb {
    let [r, g, b] = linear.map(|value| (encode(value).clamp(0.0, 1.0) * 255.0).round() as u8);
    Rgb { r, g, b }
}

/// 色相方向 (a, b) 上，各 LMS 分量立方根随彩度的变化率。
fn lms_slopes(a: f64, b: f64) -> Vec3 {
    LAB_TO_LMS.map(|row| row[1] * a + row[2] * b)
}

/// 色相 (a, b) 在 sRGB 内的最大饱和度（C/L）：多项式近似加一步 Halley 迭代。
fn max_saturation(a: f64, b: f64) -> f64 {
    let channel = SATURATION_FIT
        .iter()
        .position(|([x, y], _)| x * a + y * b > 1.0)
        .unwrap_or(2);
    let [k0, k1, k2, k3, k4] = SATURATION_FIT[channel].1;
    let weights = LMS_TO_LINEAR_SRGB[channel];
    let saturation = k0 + k1 * a + k2 * b + k3 * a * a + k4 * a * b;
    let slopes = lms_slopes(a, b);
    let base = slopes.map(|k| 1.0 + saturation * k);
    let f = dot(weights, base.map(|value| value.powi(3)));
    let f1 = dot(weights, each(|i| 3.0 * slopes[i] * base[i].powi(2)));
    let f2 = dot(weights, each(|i| 6.0 * slopes[i].powi(2) * base[i]));
    saturation - (f * f1) / (f1 * f1 - 0.5 * f * f2)
}

fn each(value: impl Fn(usize) -> f64) -> Vec3 {
    [value(0), value(1), value(2)]
}

/// 该色相下最饱和的 sRGB 颜色的亮度与彩度。
fn cusp(a: f64, b: f64) -> (f64, f64) {
    let saturation = max_saturation(a, b);
    let peak = lab_to_linear([1.0, saturation * a, saturation * b])
        .into_iter()
        .fold(f64::NEG_INFINITY, f64::max);
    let lightness = (1.0 / peak).cbrt();
    (lightness, lightness * saturation)
}

/// 固定亮度时，彩度到多大离开 sRGB。
fn max_chroma(a: f64, b: f64, lightness: f64, (cusp_l, cusp_c): (f64, f64)) -> f64 {
    if lightness <= cusp_l {
        return cusp_c * lightness / cusp_l;
    }
    // 上半部分：先取三角形边，再对每个到达 1 的通道做一步 Halley 迭代。
    let t = cusp_c * (lightness - 1.0) / (cusp_l - 1.0);
    let slopes = lms_slopes(a, b);
    let lms = slopes.map(|k| lightness + t * k);
    let cubes = lms.map(|value| value.powi(3));
    let first = each(|i| 3.0 * slopes[i] * lms[i].powi(2));
    let second = each(|i| 6.0 * slopes[i].powi(2) * lms[i]);
    let step = LMS_TO_LINEAR_SRGB
        .map(|row| {
            let f = dot(row, cubes) - 1.0;
            let f1 = dot(row, first);
            let f2 = dot(row, second);
            let u = f1 / (f1 * f1 - 0.5 * f * f2);
            if u >= 0.0 { -f * u } else { f64::MAX }
        })
        .into_iter()
        .fold(f64::INFINITY, f64::min);
    t + step
}

/// OKHSL 在亮度 L、色相 (a, b) 处的三个彩度参考点。
fn chroma_stops(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let peak = cusp(a, b);
    let c_max = max_chroma(a, b, l, peak);
    let k = c_max / f64::min(l * (peak.1 / peak.0), (1.0 - l) * (peak.1 / (1.0 - peak.0)));
    let mid_s = 0.11516993
        + 1.0
            / (7.4477897
                + 4.1590124 * b
                + a * (-2.19557347
                    + 1.75198401 * b
                    + a * (-2.13704948 - 10.02301043 * b
                        + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
    let mid_t = 0.11239642
        + 1.0
            / (1.6132032 - 0.68124379 * b
                + a * (0.40370612
                    + 0.90148123 * b
                    + a * (-0.27087943
                        + 0.6122399 * b
                        + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
    let c_mid = 0.9
        * k
        * (1.0 / (1.0 / (l * mid_s).powi(4) + 1.0 / ((1.0 - l) * mid_t).powi(4)))
            .sqrt()
            .sqrt();
    let c0 = (1.0 / (1.0 / (l * 0.4).powi(2) + 1.0 / ((1.0 - l) * 0.8).powi(2))).sqrt();
    (c0, c_mid, c_max)
}

impl From<Okhsl> for Rgb {
    fn from(color: Okhsl) -> Self {
        let l = oklab_lightness(color.l);
        if l <= 0.0 || l >= 1.0 || color.s <= 0.0 {
            return linear_to_rgb(lab_to_linear([l, 0.0, 0.0]));
        }
        let angle = color.h.rem_euclid(360.0) / 180.0 * PI;
        let (a, b) = (angle.cos(), angle.sin());
        let (c0, c_mid, c_max) = chroma_stops(l, a, b);
        // 彩度从 0 起，在 s = 0.8 处到 c_mid，s = 1 处到 c_max。
        let chroma = if color.s < 0.8 {
            let t = 1.25 * color.s;
            let k1 = 0.8 * c0;
            t * k1 / (1.0 - (1.0 - k1 / c_mid) * t)
        } else {
            let t = 5.0 * (color.s - 0.8);
            let k1 = 0.2 * c_mid.powi(2) * 1.25 * 1.25 / c0;
            c_mid + t * k1 / (1.0 - (1.0 - k1 / (c_max - c_mid)) * t)
        };
        linear_to_rgb(lab_to_linear([l, chroma * a, chroma * b]))
    }
}

impl From<Oklch> for Rgb {
    /// 超出 sRGB 时保持色相和亮度，二分降低彩度。
    fn from(color: Oklch) -> Self {
        let (sin, cos) = (color.h / 180.0 * PI).sin_cos();
        let at = |chroma: f64| lab_to_linear([color.l, chroma * cos, chroma * sin]);
        let fits = |linear: &Vec3| linear.iter().all(|c| (-1e-7..=1.0 + 1e-7).contains(c));
        let direct = at(color.c);
        if fits(&direct) {
            return linear_to_rgb(direct);
        }
        let (mut best, mut low, mut high) = (at(0.0), 0.0, color.c);
        for _ in 0..20 {
            let chroma = (low + high) / 2.0;
            let candidate = at(chroma);
            if fits(&candidate) {
                low = chroma;
                best = candidate;
            } else {
                high = chroma;
            }
        }
        linear_to_rgb(best)
    }
}

impl Rgb {
    fn oklab(self) -> Vec3 {
        let linear = [self.r, self.g, self.b].map(|channel| decode(f64::from(channel) / 255.0));
        multiply(
            &LMS_TO_LAB,
            multiply(&LINEAR_SRGB_TO_LMS, linear).map(f64::cbrt),
        )
    }

    pub(crate) fn oklch(self) -> Oklch {
        let [l, a, b] = self.oklab();
        Oklch {
            l,
            c: a.hypot(b),
            h: (b.atan2(a) * 180.0 / PI + 360.0) % 360.0,
        }
    }

    pub(crate) fn okhsl(self) -> Okhsl {
        let [l, a, b] = self.oklab();
        let chroma = a.hypot(b);
        let lightness = okhsl_lightness(l);
        if chroma < 1e-9 || lightness <= 0.0 || lightness >= 1.0 {
            return Okhsl {
                h: 0.0,
                s: 0.0,
                l: lightness,
            };
        }
        let (c0, c_mid, c_max) = chroma_stops(l, a / chroma, b / chroma);
        let saturation = if chroma < c_mid {
            let k1 = 0.8 * c0;
            0.8 * (chroma / (k1 + (1.0 - k1 / c_mid) * chroma))
        } else {
            let k1 = 0.2 * c_mid.powi(2) * 1.25 * 1.25 / c0;
            let offset = chroma - c_mid;
            0.8 + 0.2 * (offset / (k1 + (1.0 - k1 / (c_max - c_mid)) * offset))
        };
        Okhsl {
            h: (b.atan2(a) * 180.0 / PI + 360.0) % 360.0,
            s: saturation.clamp(0.0, 1.0),
            l: lightness,
        }
    }

    /// WCAG 2 对比度，1–21。
    pub(crate) fn contrast(self, other: Rgb) -> f64 {
        let luminance = |color: Rgb| {
            let [r, g, b] = [color.r, color.g, color.b].map(|c| decode(f64::from(c) / 255.0));
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(self), luminance(other));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// 最接近的 256 色编号，给不支持真彩色的终端。
    pub(crate) fn indexed(self) -> u8 {
        const CUBE: [i32; 6] = [0, 95, 135, 175, 215, 255];
        let nearest = |target: i32, values: &mut dyn Iterator<Item = i32>| {
            values
                .enumerate()
                .min_by_key(|(_, value)| (target - value).abs())
                .map_or(0, |(index, _)| index)
        };
        let channels = [self.r, self.g, self.b].map(i32::from);
        let distance = |other: [i32; 3]| {
            let d: Vec<f64> = (0..3)
                .map(|i| f64::from(channels[i] - other[i]).powi(2))
                .collect();
            d[0] * 0.299 + d[1] * 0.587 + d[2] * 0.114
        };
        let cube = channels.map(|channel| nearest(channel, &mut CUBE.into_iter()));
        let index = 16 + 36 * cube[0] + 6 * cube[1] + cube[2];
        let gray = (0.299 * f64::from(channels[0])
            + 0.587 * f64::from(channels[1])
            + 0.114 * f64::from(channels[2]))
        .round() as i32;
        let step = nearest(gray, &mut (0..24).map(|i| 8 + i * 10));
        let value = 8 + step as i32 * 10;
        let spread = channels.iter().max().unwrap() - channels.iter().min().unwrap();
        if spread < 10 && distance([value; 3]) < distance(cube.map(|i| CUBE[i])) {
            232 + step as u8
        } else {
            index as u8
        }
    }
}

/// 主题文件里的字符串颜色：`#rgb`、`#rrggbb`、`okhsl(234 3% 89%)`、`oklch(80% 0.1 150)`。
pub(crate) fn parse(value: &str) -> Option<Rgb> {
    if let Some(hex) = value.strip_prefix('#') {
        return parse_hex(hex);
    }
    let value = value.trim().to_ascii_lowercase();
    let (space, body) = value.strip_suffix(')')?.split_once('(')?;
    let parts: Vec<&str> = body.split_whitespace().collect();
    let [first, second, third] = parts[..] else {
        return None;
    };
    let number = |text: &str| text.parse::<f64>().ok().filter(|number| number.is_finite());
    let degrees = |text: &str| number(text.strip_suffix("deg").unwrap_or(text));
    let ratio = |text: &str| match text.strip_suffix('%') {
        Some(percent) => number(percent).map(|percent| percent / 100.0),
        None => number(text),
    };
    let unit = 0.0..=1.0;
    match space {
        "okhsl" => {
            let (h, s, l) = (degrees(first)?, ratio(second)?, ratio(third)?);
            (unit.contains(&s) && unit.contains(&l)).then(|| Okhsl { h, s, l }.into())
        }
        "oklch" => {
            let (l, c, h) = (ratio(first)?, number(second)?, degrees(third)?);
            (unit.contains(&l) && c >= 0.0).then(|| Oklch { l, c, h }.into())
        }
        _ => None,
    }
}

fn parse_hex(hex: &str) -> Option<Rgb> {
    if !hex.is_ascii() {
        return None;
    }
    let digits = match hex.len() {
        3 => hex.chars().flat_map(|digit| [digit, digit]).collect(),
        6 => hex.to_owned(),
        _ => return None,
    };
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some(Rgb {
        r: channel(0)?,
        g: channel(2)?,
        b: channel(4)?,
    })
}
