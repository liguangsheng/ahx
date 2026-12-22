//! 向终端查询颜色。须在开始读取按键事件之前完成：应答和按键走同一条输入流。

use crate::theme::{Rgb, TerminalColors};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

/// 每个终端都会回答末尾的设备属性查询，且按顺序回答，所以平时几毫秒就结束；
/// 上限只在终端什么都不回答时用到。SSH 往返慢，多等一会，免得迟到的应答被当成输入。
const TIMEOUT: Duration = Duration::from_millis(500);
const REMOTE_TIMEOUT: Duration = Duration::from_secs(2);

/// 返回终端报出的颜色，以及这段时间里用户已经敲下的文字。
pub(super) fn colors() -> (TerminalColors, String) {
    let mut request = String::from("\x1b]10;?\x07\x1b]11;?\x07");
    for index in 0..16 {
        request.push_str(&format!("\x1b]4;{index};?\x07"));
    }
    request.push_str("\x1b[c");
    let mut stdout = io::stdout();
    if stdout
        .write_all(request.as_bytes())
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return Default::default();
    }
    let remote = ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    let deadline = Instant::now() + if remote { REMOTE_TIMEOUT } else { TIMEOUT };
    let mut bytes = Vec::new();
    loop {
        let replies = parse(&bytes);
        let left = deadline.saturating_duration_since(Instant::now());
        if replies.complete || left.is_zero() || !read(&mut bytes, left) {
            return (replies.colors(), replies.typed);
        }
    }
}

#[cfg(unix)]
fn read(bytes: &mut Vec<u8>, timeout: Duration) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let stdin = io::stdin();
    let timeout = Timespec::try_from(timeout).ok();
    let ready = poll(&mut [PollFd::new(&stdin, PollFlags::IN)], timeout.as_ref());
    let mut buffer = [0; 4096];
    match ready {
        Ok(1..) => match rustix::io::read(&stdin, &mut buffer) {
            Ok(count @ 1..) => {
                bytes.extend_from_slice(&buffer[..count]);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(not(unix))]
fn read(_: &mut Vec<u8>, _: Duration) -> bool {
    false
}

#[derive(Default)]
struct Replies {
    foreground: Option<Rgb>,
    background: Option<Rgb>,
    palette: [Option<Rgb>; 16],
    typed: String,
    /// 已收到设备属性应答，颜色应答不会再来。
    complete: bool,
}

impl Replies {
    fn colors(&self) -> TerminalColors {
        let palette: Option<Vec<Rgb>> = self.palette.iter().copied().collect();
        TerminalColors {
            foreground: self.foreground,
            background: self.background,
            palette: palette.and_then(|colors| colors.try_into().ok()),
        }
    }

    // 例如 "11;rgb:1010/1c1c/1b1b" 或 "4;5;rgb:c7/92/b4"。
    fn color(&mut self, body: &str) {
        let Some((target, value)) = body.rsplit_once(';') else {
            return;
        };
        let color = parse_color(value);
        match target.split_once(';') {
            None if target == "10" => self.foreground = color,
            None if target == "11" => self.background = color,
            Some(("4", index)) => {
                if let Some(slot) = index
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| self.palette.get_mut(index))
                {
                    *slot = color;
                }
            }
            _ => {}
        }
    }
}

fn parse(bytes: &[u8]) -> Replies {
    let mut replies = Replies::default();
    let text = String::from_utf8_lossy(bytes);
    let mut rest = text.as_ref();
    while let Some(start) = rest.find('\x1b') {
        replies.typed.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        if let Some(body) = rest.strip_prefix(']') {
            // 以 BEL 或 ESC \ 结束；没收全的留到下一次。
            let Some(end) = body.find(['\x07', '\x1b']) else {
                return replies;
            };
            replies.color(&body[..end]);
            rest = body[end..]
                .strip_prefix("\x1b\\")
                .unwrap_or(&body[end..])
                .trim_start_matches('\x07');
        } else if let Some(body) = rest.strip_prefix('[') {
            let Some(end) = body.find(|c: char| ('@'..='~').contains(&c)) else {
                return replies;
            };
            replies.complete |= body.starts_with('?') && body[end..].starts_with('c');
            rest = &body[end + 1..];
        }
    }
    replies.typed.push_str(rest);
    // 回车、退格等控制键没有对应的文字，丢弃。
    replies.typed.retain(|c| !c.is_control());
    replies
}

// 每个通道 1–4 位十六进制，按位数换算到 0–255；也有终端直接回 #rrggbb。
fn parse_color(value: &str) -> Option<Rgb> {
    let channel = |digits: &str| {
        let max = 16u32.checked_pow(digits.len() as u32)?.checked_sub(1)?;
        let value = u32::from_str_radix(digits, 16).ok()?;
        (max > 0).then(|| (f64::from(value) / f64::from(max) * 255.0).round() as u8)
    };
    let parts: Vec<&str> = match value.strip_prefix('#') {
        Some(hex) if hex.is_ascii() && hex.len() % 3 == 0 && !hex.is_empty() => {
            let size = hex.len() / 3;
            (0..3).map(|i| &hex[i * size..(i + 1) * size]).collect()
        }
        Some(_) => return None,
        None => value.split_once(':')?.1.split('/').collect(),
    };
    // rgba: 的第四个通道忽略。
    let [r, g, b, ..] = parts[..] else {
        return None;
    };
    Some(Rgb {
        r: channel(r)?,
        g: channel(g)?,
        b: channel(b)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(r: u8, g: u8, b: u8) -> Option<Rgb> {
        Some(Rgb { r, g, b })
    }

    #[test]
    fn replies_are_collected_and_typed_text_is_kept() {
        let mut stream = String::from("he\x1b]10;rgb:e6e6/dcdc/c4c4\x1b\\\x1b]11;rgb:10/1c/1b\x07");
        for index in 0..16 {
            stream.push_str(&format!(
                "\x1b]4;{index};rgb:0000/0000/{index:02x}{index:02x}\x07"
            ));
        }
        stream.push_str("你\x1b[?62;4c\r");
        let replies = parse(stream.as_bytes());
        assert!(replies.complete);
        assert_eq!(replies.typed, "he你");
        let colors = replies.colors();
        assert_eq!(colors.foreground, rgb(0xe6, 0xdc, 0xc4));
        assert_eq!(colors.background, rgb(0x10, 0x1c, 0x1b));
        assert_eq!(colors.palette.unwrap()[9], Rgb { r: 0, g: 0, b: 9 });
    }

    #[test]
    fn partial_replies_wait_for_the_rest() {
        let replies = parse(b"\x1b]11;rgb:10/1c/1b\x07\x1b]4;0;rgb:21");
        assert!(!replies.complete);
        assert_eq!(replies.colors().background, rgb(0x10, 0x1c, 0x1b));
        // 调色板不全时当作没有，色相改用主题自带的。
        assert!(replies.colors().palette.is_none());
        assert!(!parse(b"\x1b[?62;").complete);
        assert!(!parse(b"\x1b[A").complete);
    }

    #[test]
    fn color_values_scale_by_their_digit_count() {
        assert_eq!(parse_color("rgb:f/8/0"), rgb(255, 136, 0));
        assert_eq!(parse_color("rgba:ffff/8080/0000/ffff"), rgb(255, 128, 0));
        assert_eq!(parse_color("#101c1b"), rgb(0x10, 0x1c, 0x1b));
        assert_eq!(parse_color("#10101c1c1b1b"), rgb(0x10, 0x1c, 0x1b));
        for value in ["", "rgb:", "rgb:1/2", "rgb:g/0/0", "#12", "red"] {
            assert_eq!(parse_color(value), None, "{value}");
        }
    }
}
