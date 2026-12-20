//! Key names / characters -> X11 keysyms as used by RFB.

use anyhow::{Result, bail};

pub const SHIFT: u32 = 0xffe1;
pub const CTRL: u32 = 0xffe3;
pub const ALT: u32 = 0xffe9; // Option on the Mac
// ponytail: guess; some macOS servers expect Meta_L (0xffe7) for Command. One constant to flip.
pub const CMD: u32 = 0xffeb;

pub fn char_keysym(c: char) -> u32 {
    match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        '\u{8}' => 0xff08,
        c if (0x20..=0x7e).contains(&(c as u32)) || (0xa0..=0xff).contains(&(c as u32)) => c as u32,
        c => 0x0100_0000 + c as u32,
    }
}

fn name_keysym(t: &str) -> Option<u32> {
    Some(match t {
        "ctrl" | "control" => CTRL,
        "shift" => SHIFT,
        "alt" | "option" | "opt" => ALT,
        "cmd" | "command" | "super" | "win" | "meta" => CMD,
        "return" | "enter" => 0xff0d,
        "esc" | "escape" => 0xff1b,
        "tab" => 0xff09,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "space" => 0x20,
        "plus" => b'+' as u32,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" | "page_up" => 0xff55,
        "pagedown" | "page_down" => 0xff56,
        "capslock" => 0xffe5,
        f if f.starts_with('f') => match f[1..].parse::<u32>() {
            Ok(n @ 1..=12) => 0xffbe + n - 1,
            _ => return None,
        },
        _ => return None,
    })
}

/// "cmd+shift+4" -> keysyms in press order (modifiers first). Release in reverse.
pub fn parse_combo(s: &str) -> Result<Vec<u32>> {
    let mut out = vec![];
    for tok in s.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        let lower = tok.to_lowercase();
        if let Some(k) = name_keysym(&lower) {
            out.push(k);
        } else if tok.chars().count() == 1 {
            out.push(char_keysym(tok.chars().next().unwrap()));
        } else {
            bail!("unknown key '{tok}'");
        }
    }
    if out.is_empty() {
        bail!("empty key combination");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        assert_eq!(parse_combo("cmd+shift+4").unwrap(), vec![CMD, SHIFT, 0x34]);
        assert_eq!(parse_combo("Return").unwrap(), vec![0xff0d]);
        assert_eq!(parse_combo("F5").unwrap(), vec![0xffc2]);
        assert_eq!(parse_combo("ctrl+c").unwrap(), vec![CTRL, b'c' as u32]);
    }

    #[test]
    fn bad_combos_error() {
        assert!(parse_combo("bogus").is_err());
        assert!(parse_combo("f13").is_err());
        assert!(parse_combo("").is_err());
    }

    #[test]
    fn chars() {
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('é'), 0xe9);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
        assert_eq!(char_keysym('\n'), 0xff0d);
    }
}
