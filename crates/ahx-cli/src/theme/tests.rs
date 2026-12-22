use super::*;
use serde_json::json;
use std::path::PathBuf;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/pi_theme.json")).unwrap()
}

fn hex(value: &Value) -> Option<Rgb> {
    value.as_str().and_then(color::parse)
}

fn display(case: &Value) -> Display {
    let palette = case["palette"].as_array().map(|colors| {
        let colors: Vec<Rgb> = colors.iter().map(|value| hex(value).unwrap()).collect();
        colors.try_into().unwrap()
    });
    Display {
        colors: TerminalColors {
            foreground: hex(&case["foreground"]),
            background: hex(&case["background"]),
            palette,
        },
        true_color: true,
        dark_hint: None,
    }
}

/// 样本里的颜色：`""` 是终端默认，数字是 ANSI 编号，其余为十六进制。
fn expected(value: &Value) -> Color {
    match value.as_u64() {
        Some(index) => Color::Indexed(index as u8),
        None => hex(value).map_or(Color::Reset, |c| Color::Rgb(c.r, c.g, c.b)),
    }
}

#[test]
fn system_theme_matches_pi_for_every_terminal() {
    for case in fixture()["system"].as_array().unwrap() {
        let theme = Theme::system(&display(case));
        for &token in Token::ALL {
            assert_eq!(
                theme.color(token),
                expected(&case["colors"][token.name()]),
                "{} on {} / {}",
                token.name(),
                case["background"],
                case["foreground"],
            );
        }
        let faint: Vec<&str> = theme.faint.iter().map(|token| token.name()).collect();
        let dim = case["dim"].as_array().unwrap();
        assert_eq!(faint.len(), dim.len());
        assert!(
            dim.iter()
                .all(|name| faint.contains(&name.as_str().unwrap()))
        );
    }
}

#[test]
fn built_in_themes_resolve_to_the_same_colors_as_pi() {
    for name in ["dark", "light"] {
        let (theme, error) = Theme::load(Some(name), &plain(), &PathBuf::new());
        assert_eq!(error, None);
        for &token in Token::ALL {
            assert_eq!(
                theme.color(token),
                expected(&fixture()[name][token.name()]),
                "{name}: {}",
                token.name()
            );
        }
    }
}

fn plain() -> Display {
    Display {
        true_color: true,
        ..Display::default()
    }
}

/// 只改几项的完整主题文件。
fn theme_file(change: impl FnOnce(&mut Value)) -> String {
    let mut theme: Value = serde_json::from_str(include_str!("dark.json")).unwrap();
    change(&mut theme);
    theme.to_string()
}

#[test]
fn a_pair_follows_the_terminal_background() {
    let light = Display {
        colors: TerminalColors {
            background: color::parse("#fafafa"),
            ..TerminalColors::default()
        },
        ..plain()
    };
    let color = |display: &Display| {
        let (theme, error) = Theme::load(Some("light/dark"), display, &PathBuf::new());
        assert_eq!(error, None);
        theme.color(Token::UserMessageBg)
    };
    assert_eq!(
        color(&light),
        expected(&fixture()["light"]["userMessageBg"])
    );
    // 终端没报背景时按深色处理，除非 COLORFGBG 另有说明。
    assert_eq!(
        color(&plain()),
        expected(&fixture()["dark"]["userMessageBg"])
    );
    let hinted = Display {
        dark_hint: Some(false),
        ..plain()
    };
    assert_eq!(
        color(&hinted),
        expected(&fixture()["light"]["userMessageBg"])
    );
}

#[test]
fn theme_files_accept_every_color_form() {
    let text = theme_file(|theme| {
        theme["vars"]["brand"] = json!("#123");
        theme["vars"]["alias"] = json!("brand");
        theme["colors"]["accent"] = json!("alias");
        theme["colors"]["text"] = json!("");
        theme["colors"]["border"] = json!(208);
        theme["colors"]["error"] = json!("oklch(100% 0.3 150)");
        theme["colors"]
            .as_object_mut()
            .unwrap()
            .remove("thinkingMax");
    });
    let theme = Theme::new(&parse(&text).unwrap(), Vec::new(), true);
    assert_eq!(theme.color(Token::Accent), Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(theme.color(Token::Text), Color::Reset);
    assert_eq!(theme.color(Token::Border), Color::Indexed(208));
    // 超出 sRGB 时降低彩度：最亮处只能是白。
    assert_eq!(theme.color(Token::Error), Color::Rgb(255, 255, 255));
    assert_eq!(
        theme.color(Token::ThinkingMax),
        theme.color(Token::ThinkingXhigh)
    );
}

#[test]
fn broken_themes_fall_back_to_system_with_a_reason() {
    let folder = tempfile::tempdir().unwrap();
    let cases = [
        ("loop", "Circular variable reference"),
        ("unknown", "Variable reference not found: nope"),
        ("incomplete", "missing color accent"),
        ("absent", "Theme not found"),
    ];
    let write = |name: &str, change: fn(&mut Value)| {
        fs::write(
            folder.path().join(format!("{name}.json")),
            theme_file(change),
        )
        .unwrap();
    };
    write("loop", |theme| {
        theme["vars"] = json!({"a": "b", "b": "a"});
        theme["colors"]["accent"] = json!("a");
    });
    write("unknown", |theme| theme["colors"]["accent"] = json!("nope"));
    write("incomplete", |theme| {
        theme["colors"].as_object_mut().unwrap().remove("accent");
    });
    for (name, reason) in cases {
        let (theme, error) = Theme::load(Some(name), &plain(), folder.path());
        let error = error.expect("a broken theme reports why");
        assert!(error.contains(reason), "{name}: {error}");
        assert_eq!(theme.color(Token::Accent), Color::Indexed(5));
    }
}

#[test]
fn colors_are_reduced_for_terminals_without_true_color() {
    let limited = Display {
        true_color: false,
        ..display(&fixture()["system"][0])
    };
    let theme = Theme::system(&limited);
    for &token in Token::ALL {
        assert!(!matches!(theme.color(token), Color::Rgb(..)));
    }
    assert_eq!(color::parse("#ff8700").unwrap().indexed(), 208);
    assert_eq!(color::parse("#808080").unwrap().indexed(), 244);
}
