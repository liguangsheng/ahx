//! `system` 主题：从终端自己的背景、前景和 16 色调色板推算整套颜色，算法同 Pi 的 `system-theme.js`。
//!
//! 每个槽位属于一个色族（决定色相），并带有对比要求：在背景和它会出现的底色上要达到某一档。
//! 色相和饱和度取自调色板，终端没报调色板时用色族自带的；亮度只由对比要求决定。
//!
//! 按终端报出的信息分三档：
//! - 背景和调色板：色相取自调色板，亮度取自背景；
//! - 只有背景：用色族自带的色相；
//! - 都没有：直接用 ANSI 编号和默认色，由终端自己渲染。

use super::{
    color::{Okhsl, Oklch, Rgb, okhsl_lightness},
    token::Token,
};

/// 终端对颜色查询的应答；没应答的为 None。
#[derive(Clone, Debug, Default)]
pub(crate) struct TerminalColors {
    pub(crate) foreground: Option<Rgb>,
    pub(crate) background: Option<Rgb>,
    pub(crate) palette: Option<[Rgb; 16]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Swatch {
    /// 终端默认的前景或背景色。
    Default,
    Rgb(Rgb),
    Ansi(u8),
}

pub(super) struct Generated {
    pub(super) swatches: Vec<(Token, Swatch)>,
    /// 用暗淡属性而不是颜色区分的槽位，只在第三档出现。
    pub(super) faint: Vec<Token>,
}

struct Family {
    hue: f64,
    min: f64,
    max: f64,
    slot: usize,
    neutral: bool,
}

const fn family(hue: f64, min: f64, max: f64, slot: usize) -> Family {
    Family {
        hue,
        min,
        max,
        slot,
        neutral: false,
    }
}

const NEUTRAL: Family = Family {
    neutral: true,
    ..family(231.49, 0.02, 0.08, 8)
};
const BLUE: Family = family(231.49, 0.1, 0.68, 4);
const GREEN: Family = family(158.68, 0.1, 0.76, 2);
const RED: Family = family(20.0, 0.1, 0.92, 1);
const YELLOW: Family = family(82.36, 0.5, 1.0, 3);
const ORANGE: Family = family(52.0, 0.12, 0.85, 3);
const VIOLET: Family = family(295.0, 0.2, 0.6, 5);
const CALAMINE: Family = family(202.43, 0.1, 0.74, 6);

fn token_family(token: Token) -> Family {
    use Token::*;
    match token {
        SelectedBg | UserMessageBg | Border | MdLink | SyntaxKeyword => BLUE,
        SearchMatchBg | SyntaxString => ORANGE,
        CustomMessageBg | Accent | BorderAccent | CustomMessageLabel | MdCode | MdListBullet
        | SyntaxType => VIOLET,
        ToolSuccessBg | Success | MdCodeBlock | ToolDiffAdded | BashMode | SyntaxNumber => GREEN,
        ToolErrorBg | Error | ToolDiffRemoved => RED,
        SyntaxVariable => CALAMINE,
        Warning | MdHeading | SyntaxFunction => YELLOW,
        ThinkingMinimal => family(231.49, 0.08, 0.2, 4),
        ThinkingLow => family(231.49, 0.2, 0.45, 4),
        ThinkingMedium => family(263.25, 0.3, 0.6, 6),
        ThinkingHigh => family(295.0, 0.4, 0.75, 5),
        ThinkingXhigh => family(337.5, 0.5, 0.85, 13),
        ThinkingMax => family(20.0, 0.95, 1.0, 1),
        _ => NEUTRAL,
    }
}

/// 有几个槽位换用别的调色板颜色，免得和相近的槽位同色。
fn palette_slot(token: Token) -> usize {
    match token {
        Token::SyntaxString => 2,
        Token::SyntaxNumber => 5,
        Token::SearchMatchBg => 3,
        _ => token_family(token).slot,
    }
}

/// 目标亮度曲线：给出底色的 OKLab 亮度，求前景需要的亮度。底色亮度在 reach 之外时达不到。
struct Curve {
    coefficients: [f64; 6],
    reach: (f64, f64),
}

const fn curve(coefficients: [f64; 6], low: f64, high: f64) -> Curve {
    Curve {
        coefficients,
        reach: (low, high),
    }
}

/// 一档对比：深色背景和浅色背景各一条曲线。
struct Level {
    dark: Curve,
    light: Curve,
}

const PANEL: Level = Level {
    dark: curve(
        [0.29131, -0.39746, 2.33185, -0.85524, -1.2076, 0.86276],
        0.0,
        0.979,
    ),
    light: curve(
        [-3.74073, 27.94549, -78.44258, 112.6798, -79.60015, 22.11277],
        0.348,
        1.0,
    ),
};
const TRACK: Level = Level {
    dark: curve(
        [0.39028, -0.23015, 0.83573, 2.43829, -4.38292, 2.01582],
        0.0,
        0.946,
    ),
    light: curve(
        [
            -5.24921, 38.37322, -107.28833, 152.10005, -106.17127, 29.18061,
        ],
        0.368,
        1.0,
    ),
};
const SUBTLE: Level = Level {
    dark: curve(
        [0.56762, -0.02475, -0.5383, 5.12628, -7.10931, 3.17324],
        0.0,
        0.848,
    ),
    light: curve(
        [
            -232.85459,
            1376.54473,
            -3249.11801,
            3827.91186,
            -2248.29472,
            526.55751,
        ],
        0.657,
        1.0,
    ),
};
const THUMB: Level = Level {
    dark: curve(
        [0.60323, 0.00278, -0.73328, 5.57157, -7.68067, 3.46933],
        0.0,
        0.823,
    ),
    light: curve(
        [
            -82.89897,
            511.01355,
            -1255.98095,
            1540.76821,
            -940.68087,
            228.58523,
        ],
        0.586,
        1.0,
    ),
};
const READABLE: Level = Level {
    dark: curve(
        [0.66937, 0.04704, -1.06871, 6.43941, -8.9332, 4.17229],
        0.0,
        0.77,
    ),
    light: curve(
        [
            -1554.52576,
            8733.56817,
            -19604.93507,
            21977.72696,
            -12300.99599,
            2749.81288,
        ],
        0.751,
        1.0,
    ),
};
const EMPHASIS: Level = Level {
    dark: curve(
        [0.7303, 0.07695, -1.31626, 7.1681, -10.14436, 4.92846],
        0.0,
        0.712,
    ),
    light: curve(
        [
            -4948.31942,
            26870.91986,
            -58334.48399,
            63280.17197,
            -34298.01053,
            7430.30146,
        ],
        0.811,
        1.0,
    ),
};
const TEXT_ON_PANEL: Level = Level {
    dark: curve(
        [0.86713, 0.05232, -0.89428, 4.79014, -5.5432, 1.75023],
        0.0,
        0.542,
    ),
    light: curve(
        [
            -8570.89457,
            43954.60805,
            -90084.00702,
            92220.6791,
            -47152.15802,
            9632.27113,
        ],
        0.867,
        1.0,
    ),
};
const TEXT: Level = Level {
    dark: curve(
        [0.89242, 0.02311, -0.44862, 2.34417, -0.06084, -2.63844],
        0.0,
        0.5,
    ),
    light: curve(
        [
            -2004.67048,
            6664.47299,
            -6060.70202,
            -1792.61209,
            5133.82359,
            -1939.85583,
        ],
        0.894,
        1.0,
    ),
};
/// thinking 档位由低到高，边线逐级变亮。
const THINKING: [Level; 7] = [
    Level {
        dark: curve(
            [0.52988, -0.05809, -0.30924, 4.63567, -6.52933, 2.89108],
            0.0,
            0.873,
        ),
        light: curve(
            [
                -28.27749, 182.85284, -469.62416, 603.15916, -384.59976, 97.35147,
            ],
            0.51,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.55278, -0.03667, -0.45659, 4.95347, -6.90265, 3.0706],
            0.0,
            0.858,
        ),
        light: curve(
            [
                -37.10484, 235.86282, -596.62344, 754.3633, -474.00763, 118.3551,
            ],
            0.535,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.57486, -0.01765, -0.58987, 5.25227, -7.27175, 3.25532],
            0.0,
            0.842,
        ),
        light: curve(
            [
                -59.89653, 377.05024, -945.07843, 1182.03145, -734.96375, 181.68658,
            ],
            0.556,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.59621, -0.00062, -0.71148, 5.53588, -7.6392, 3.44606],
            0.0,
            0.827,
        ),
        light: curve(
            [
                -72.07122,
                445.84082,
                -1099.57352,
                1353.88793,
                -829.53392,
                202.26164,
            ],
            0.58,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.61691, 0.01462, -0.82288, 5.80651, -8.00641, 3.64333],
            0.0,
            0.811,
        ),
        light: curve(
            [
                -110.14338,
                674.21488,
                -1645.75941,
                2004.32367,
                -1215.15899,
                293.3183,
            ],
            0.6,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.63702, 0.02826, -0.92498, 6.06465, -8.37246, 3.84651],
            0.0,
            0.795,
        ),
        light: curve(
            [
                -175.47701,
                1063.54495,
                -2570.70594,
                3098.80776,
                -1860.15527,
                444.76392,
            ],
            0.62,
            1.0,
        ),
    },
    Level {
        dark: curve(
            [0.65658, 0.04044, -1.01835, 6.30989, -8.73529, 4.05439],
            0.0,
            0.779,
        ),
        light: curve(
            [
                -183.81712,
                1094.70055,
                -2602.68539,
                3088.71276,
                -1826.91131,
                430.75931,
            ],
            0.643,
            1.0,
        ),
    },
];

use Token::*;

const PANELS: [Token; 7] = [
    UserMessageBg,
    ToolPendingBg,
    ToolSuccessBg,
    ToolErrorBg,
    SelectedBg,
    SearchMatchBg,
    CustomMessageBg,
];
/// 正文类槽位：终端自己的前景够清楚时直接用它。
const FOREGROUND: [Token; 3] = [Token::Text, UserMessageText, ToolTitle];
/// 正文在所处底色上至少要达到的 WCAG 2 对比度。
const MIN_CONTRAST: f64 = 4.5;

/// 槽位会出现在哪些底色上；None 是终端背景。
type Surfaces = &'static [Option<Token>];

const ON_BACKGROUND: Surfaces = &[None];
const ON_TOOLS: Surfaces = &[
    None,
    Some(ToolPendingBg),
    Some(ToolSuccessBg),
    Some(ToolErrorBg),
];
const ON_LISTS: Surfaces = &[
    None,
    Some(SelectedBg),
    Some(ToolPendingBg),
    Some(ToolSuccessBg),
    Some(ToolErrorBg),
];
const ON_ALL_BUT_USER: Surfaces = &[
    None,
    Some(SelectedBg),
    Some(CustomMessageBg),
    Some(ToolPendingBg),
    Some(ToolSuccessBg),
    Some(ToolErrorBg),
];
const ON_MESSAGES: Surfaces = &[None, Some(UserMessageBg), Some(CustomMessageBg)];
const ON_ALL_BUT_LISTS: Surfaces = &[
    None,
    Some(UserMessageBg),
    Some(CustomMessageBg),
    Some(ToolPendingBg),
    Some(ToolSuccessBg),
    Some(ToolErrorBg),
];
const ON_CUSTOM: Surfaces = &[
    Some(CustomMessageBg),
    Some(ToolPendingBg),
    Some(ToolSuccessBg),
    Some(ToolErrorBg),
];
const ON_TOOL_PANELS: Surfaces = &[Some(ToolPendingBg), Some(ToolSuccessBg), Some(ToolErrorBg)];

/// 每个槽位的对比要求；要求多条时取最严的。
fn rules(token: Token) -> &'static [(Surfaces, &'static Level)] {
    match token {
        UserMessageBg | ToolPendingBg | ToolSuccessBg | ToolErrorBg | SelectedBg
        | SearchMatchBg | CustomMessageBg => &[(ON_BACKGROUND, &PANEL)],
        Token::Text => &[
            (ON_BACKGROUND, &TEXT),
            (&[Some(SelectedBg)], &TEXT_ON_PANEL),
        ],
        UserMessageText => &[(&[Some(UserMessageBg)], &TEXT_ON_PANEL)],
        ToolTitle => &[(ON_TOOL_PANELS, &TEXT_ON_PANEL)],
        Accent | Success | Error | Warning => &[(ON_LISTS, &READABLE)],
        Muted | CustomMessageLabel => &[(ON_ALL_BUT_USER, &READABLE)],
        Dim => &[(ON_ALL_BUT_USER, &SUBTLE)],
        CustomMessageText => &[(ON_CUSTOM, &READABLE)],
        ToolOutput | ToolDiffAdded | ToolDiffRemoved | ToolDiffContext => &[(ON_TOOLS, &READABLE)],
        MdHeading | MdLink | MdLinkUrl | MdCode | MdQuote | MdCodeBlockBorder | MdListBullet => {
            &[(ON_MESSAGES, &READABLE)]
        }
        MdCodeBlock | MdQuoteBorder | MdHr | SyntaxComment | SyntaxKeyword | SyntaxFunction
        | SyntaxVariable | SyntaxString | SyntaxNumber | SyntaxType | SyntaxOperator
        | SyntaxPunctuation => &[(ON_ALL_BUT_LISTS, &READABLE)],
        SearchMatchText => &[(&[Some(SearchMatchBg)], &READABLE)],
        ThinkingText | BashMode | Border | BorderAccent => &[(ON_BACKGROUND, &READABLE)],
        BorderMuted => &[(ON_BACKGROUND, &SUBTLE)],
        ScrollbarTrack => &[(ON_BACKGROUND, &TRACK)],
        ScrollbarThumb => &[(&[Some(ScrollbarTrack)], &THUMB)],
        ThinkingOff => &[(ON_BACKGROUND, &THINKING[0])],
        ThinkingMinimal => &[(ON_BACKGROUND, &THINKING[1])],
        ThinkingLow => &[(ON_BACKGROUND, &THINKING[2])],
        ThinkingMedium => &[(ON_BACKGROUND, &THINKING[3])],
        ThinkingHigh => &[(ON_BACKGROUND, &THINKING[4])],
        ThinkingXhigh => &[(ON_BACKGROUND, &THINKING[5])],
        ThinkingMax => &[(ON_BACKGROUND, &THINKING[6])],
    }
}

/// 饱和度随亮度的权重：中间为 1，黑白两端为 0。
fn bell(lightness: f64) -> f64 {
    let gaussian = |x: f64| (-(x - 0.5).powi(2) / (2.0 * 0.25 * 0.25)).exp();
    (gaussian(lightness) - gaussian(0.0)) / (1.0 - gaussian(0.0))
}

/// 把来源颜色的色相搬到另一个亮度。彩度不超过来源，柔和的调色板搬过去仍然柔和。
fn anchored(source: Rgb, family: &Family, lightness: f64) -> Rgb {
    let (hsl, chroma) = (source.okhsl(), source.oklch().c);
    let relative = |l: f64| {
        let floor = family.min / family.max;
        floor + (1.0 - floor) * bell(l)
    };
    let anchor = relative(hsl.l);
    let falloff = if anchor > 0.0 {
        (relative(lightness) / anchor).min(1.0)
    } else {
        1.0
    };
    let color = Rgb::from(Okhsl {
        h: hsl.h,
        s: hsl.s * falloff,
        l: lightness,
    });
    let (cap, now) = (chroma * falloff, color.oklch());
    if now.c <= cap {
        color
    } else {
        Rgb::from(Oklch {
            l: now.l,
            c: cap,
            h: hsl.h,
        })
    }
}

/// 终端是深色还是浅色。以它自己的前景方向为准；前景说明不了时看黑白哪种字更清楚。
pub(super) fn is_dark(background: Rgb, foreground: Option<Rgb>) -> bool {
    let white = background.contrast(Rgb {
        r: 255,
        g: 255,
        b: 255,
    });
    let black = background.contrast(Rgb { r: 0, g: 0, b: 0 });
    if let Some(foreground) = foreground {
        let (text, surface) = (foreground.oklch().l, background.oklch().l);
        let dark = text > surface;
        if (text - surface).abs() > 0.05 && (if dark { white } else { black }) >= MIN_CONTRAST {
            return dark;
        }
    }
    white >= black
}

struct Solver<'a> {
    background: Rgb,
    surface: f64,
    dark: bool,
    palette: Option<&'a [Rgb; 16]>,
}

/// 一次求解的结果，按槽位下标存放。
type Solved = [Option<Rgb>; Token::ALL.len()];

impl Solver<'_> {
    /// 离背景最远的亮度：深色背景是白，浅色背景是黑。
    fn extreme(&self) -> f64 {
        if self.dark { 1.0 } else { 0.0 }
    }

    /// 多个要求里取离背景最远的。
    fn strictest(&self, values: impl Iterator<Item = f64>) -> f64 {
        if self.dark {
            values.fold(f64::NEG_INFINITY, f64::max)
        } else {
            values.fold(f64::INFINITY, f64::min)
        }
    }

    fn paint(&self, token: Token, oklab: f64) -> Rgb {
        let lightness = okhsl_lightness(oklab);
        let family = token_family(token);
        match self.palette {
            Some(palette) => anchored(palette[palette_slot(token)], &family, lightness),
            None => Okhsl {
                h: family.hue,
                s: family.min + (family.max - family.min) * bell(lightness),
                l: lightness,
            }
            .into(),
        }
    }

    fn reach(&self, level: &Level, surface: f64) -> Option<f64> {
        let curve = if self.dark { &level.dark } else { &level.light };
        let (low, high) = curve.reach;
        (low..=high).contains(&surface).then(|| {
            curve
                .coefficients
                .iter()
                .enumerate()
                .map(|(power, coefficient)| coefficient * surface.powi(power as i32))
                .sum()
        })
    }

    /// 某一档在给定底色上要的亮度。relax 从 0 到 1 时高于可读档的要求向可读档收，
    /// 从 1 到 2 时所有要求向底色收；中灰背景放不下全部档位时靠它让步。
    fn target(&self, level: &Level, surface: f64, relax: f64) -> Option<f64> {
        let reached = self.reach(level, surface);
        if reached.is_none() && relax == 0.0 {
            return None;
        }
        let distance = reached.unwrap_or(self.extreme()) - surface;
        let readable = if self.dark { &READABLE } else { &SUBTLE };
        let floor = self.reach(readable, surface).unwrap_or(self.extreme()) - surface;
        let compressed = if distance.abs() > floor.abs() {
            distance - (distance - floor) * relax.min(1.0)
        } else {
            distance
        };
        Some(surface + compressed * (1.0 - (relax - 1.0).max(0.0)))
    }

    /// 底色不能亮（或暗）到连白字（或黑字）都看不清；只在背景接近中灰时起作用。
    fn panel(&self, token: Token, lightness: f64) -> Rgb {
        let extreme = if self.dark {
            Rgb {
                r: 255,
                g: 255,
                b: 255,
            }
        } else {
            Rgb { r: 0, g: 0, b: 0 }
        };
        let readable = |l: f64| {
            let color = self.paint(token, l);
            (extreme.contrast(color) >= MIN_CONTRAST).then_some(color)
        };
        if let Some(color) = readable(lightness) {
            return color;
        }
        let (mut low, mut high) = (self.surface, lightness);
        for _ in 0..20 {
            let middle = (low + high) / 2.0;
            if readable(middle).is_some() {
                low = middle;
            } else {
                high = middle;
            }
        }
        self.paint(token, low)
    }

    fn surface_color(&self, solved: &Solved, surface: Option<Token>) -> Rgb {
        surface
            .and_then(|token| solved[token as usize])
            .unwrap_or(self.background)
    }

    fn solve(&self, relax: f64) -> Option<Solved> {
        let mut solved: Solved = [None; Token::ALL.len()];
        // 底色先于画在它上面的槽位；滚动条滑块画在滑轨上。
        let surfaces = PANELS.iter().chain([&ScrollbarTrack]);
        let rest = Token::ALL
            .iter()
            .filter(|token| !PANELS.contains(token) && **token != ScrollbarTrack);
        for &token in surfaces.chain(rest) {
            let mut targets = Vec::new();
            for (surfaces, level) in rules(token) {
                for &surface in *surfaces {
                    let below = self.surface_color(&solved, surface).oklch().l;
                    let value = self.target(level, below, relax)?;
                    if !(0.0..=1.0).contains(&value) {
                        return None;
                    }
                    targets.push(value);
                }
            }
            let lightness = self.strictest(targets.into_iter());
            solved[token as usize] = Some(if PANELS.contains(&token) {
                self.panel(token, lightness)
            } else {
                self.paint(token, lightness)
            });
        }
        Some(solved)
    }

    /// 满足全部要求的解；放不下时尽量少让步。
    fn solve_relaxed(&self) -> (Solved, f64) {
        if let Some(solved) = self.solve(0.0) {
            return (solved, 0.0);
        }
        let (mut low, mut high) = (0.0, 2.0);
        let mut best = self.solve(high).unwrap_or([None; Token::ALL.len()]);
        for _ in 0..20 {
            let middle = (low + high) / 2.0;
            match self.solve(middle) {
                Some(solved) => (best, high) = (solved, middle),
                None => low = middle,
            }
        }
        (best, high)
    }

    /// 正文颜色：终端前景明显强于次要文字时用它，否则取它的色相、调到刚好够清楚。
    fn body_text(
        &self,
        token: Token,
        solved: &Solved,
        relax: f64,
        foreground: Option<Rgb>,
    ) -> Swatch {
        let surfaces: Vec<Rgb> = rules(token)
            .iter()
            .flat_map(|(surfaces, _)| surfaces.iter())
            .map(|&surface| self.surface_color(solved, surface))
            .collect();
        let mut text = solved[token as usize];
        if let Some(foreground) = foreground {
            let targets: Option<Vec<f64>> = surfaces
                .iter()
                .map(|surface| {
                    self.target(&EMPHASIS, surface.oklch().l, relax)
                        .filter(|value| (0.0..=1.0).contains(value))
                })
                .collect();
            if let Some(targets) = targets {
                let needed = self.strictest(targets.into_iter());
                let actual = foreground.oklch().l;
                if if self.dark {
                    actual >= needed
                } else {
                    actual <= needed
                } {
                    return Swatch::Default;
                }
                text = Some(anchored(foreground, &NEUTRAL, okhsl_lightness(needed)));
            }
        }
        text.map_or(Swatch::Default, |text| {
            Swatch::Rgb(self.with_contrast(text, &surfaces))
        })
    }

    /// 把文字往白（或黑）移，直到在每个底色上都达到最低对比度。
    fn with_contrast(&self, color: Rgb, surfaces: &[Rgb]) -> Rgb {
        let meets = |candidate: Rgb| {
            surfaces
                .iter()
                .all(|surface| candidate.contrast(*surface) >= MIN_CONTRAST)
        };
        if meets(color) {
            return color;
        }
        let hsl = color.okhsl();
        let at = |l: f64| Rgb::from(Okhsl { l, ..hsl });
        let (mut low, mut high) = (hsl.l, self.extreme());
        if !meets(at(high)) {
            return at(high);
        }
        for _ in 0..20 {
            let middle = (low + high) / 2.0;
            if meets(at(middle)) {
                high = middle;
            } else {
                low = middle;
            }
        }
        at(high)
    }
}

pub(super) fn generate(terminal: &TerminalColors) -> Generated {
    let Some(background) = terminal.background else {
        return ansi();
    };
    let solver = Solver {
        background,
        surface: background.oklch().l,
        dark: is_dark(background, terminal.foreground),
        palette: terminal.palette.as_ref(),
    };
    let (solved, relax) = solver.solve_relaxed();
    let swatches = Token::ALL
        .iter()
        .map(|&token| {
            let swatch = if FOREGROUND.contains(&token) {
                solver.body_text(token, &solved, relax, terminal.foreground)
            } else {
                solved[token as usize].map_or(Swatch::Default, Swatch::Rgb)
            };
            (token, swatch)
        })
        .collect();
    Generated {
        swatches,
        faint: Vec::new(),
    }
}

/// 终端什么都没报：用 ANSI 0–15 和默认色，由它按自己的主题渲染，任何背景都能看。
/// 次要文字用暗淡属性而不是亮黑，后者在有些主题里几乎看不见；底色一律不设。
fn ansi() -> Generated {
    let swatches = Token::ALL
        .iter()
        .map(|&token| {
            let swatch = if PANELS.contains(&token) || token_family(token).neutral {
                Swatch::Default
            } else {
                Swatch::Ansi(palette_slot(token) as u8)
            };
            (token, swatch)
        })
        .collect();
    let faint = Token::ALL
        .iter()
        .copied()
        .filter(|token| {
            token_family(*token).neutral && !FOREGROUND.contains(token) && !PANELS.contains(token)
        })
        .collect();
    Generated { swatches, faint }
}
