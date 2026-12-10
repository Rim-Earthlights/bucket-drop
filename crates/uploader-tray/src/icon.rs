//! トレイアイコンの絵を、コードで描く（画像ファイルを持たずに済むので、exe 1つで完結する）。
//!
//! - 監視中:     青い角丸の四角に、白い「下向きの矢印」と「バケツ」
//! - 一時停止中: 灰色の角丸の四角に、白い「一時停止マーク（‖）」と「バケツ」
//!
//! 色だけでなく形も変えているのは、トレイのアイコンは 16〜32 ピクセルと小さく、
//! 色の違いだけだと見分けにくいため（色の見え方が人によって違うことへの配慮もある）。
//!
//! 描き方: 絵を 0.0〜1.0 の座標で「この点は図形の内側か？」という関数として書き、
//! 1ピクセルを 4×4 の点に分けて、内側に入った点の割合をそのピクセルの濃さにする。
//! こうすると、ふちがギザギザにならない（アンチエイリアス）。

use tray_icon::Icon;

/// 作るアイコンの一辺のピクセル数。表示の大きさ（DPI）に合わせて Windows が縮める。
const SIZE: u32 = 32;
/// 1ピクセルを、縦横それぞれ何個の点に分けて調べるか。
const SAMPLES: u32 = 4;

/// 背景の色（R, G, B）。
const WATCHING_BG: [u8; 3] = [0x1e, 0x88, 0xe5]; // 青
const PAUSED_BG: [u8; 3] = [0x80, 0x80, 0x80]; // 灰色
/// 絵柄の色。
const GLYPH: [u8; 3] = [0xff, 0xff, 0xff]; // 白

/// アイコンの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Watching,
    Paused,
}

/// 状態に合ったアイコンを作る。
pub fn icon(state: State) -> Result<Icon, String> {
    Icon::from_rgba(render(state), SIZE, SIZE).map_err(|e| format!("アイコンを作れませんでした: {e}"))
}

/// RGBA のピクセル列（1ピクセル4バイト、左上から右へ、上から下へ）を作る。
fn render(state: State) -> Vec<u8> {
    let bg_color = match state {
        State::Watching => WATCHING_BG,
        State::Paused => PAUSED_BG,
    };

    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for py in 0..SIZE {
        for px in 0..SIZE {
            let bg = coverage(px, py, background);
            let glyph = coverage(px, py, |x, y| background(x, y) && glyph(state, x, y));

            // 絵柄の部分は白、それ以外は背景の色。間は割合で混ぜる
            let t = if bg > 0.0 { glyph / bg } else { 0.0 };
            for c in 0..3 {
                let mixed = bg_color[c] as f32 * (1.0 - t) + GLYPH[c] as f32 * t;
                rgba.push(mixed.round() as u8);
            }
            // 背景の外（角丸の外側）は透明
            rgba.push((bg * 255.0).round() as u8);
        }
    }
    rgba
}

/// ピクセル (px, py) のうち、`inside` が true になる点の割合（0.0〜1.0）。
///
/// `inside` はクロージャでも普通の関数でも受け取れる（`impl Fn` は「呼び出せるものなら何でも」の意味）。
fn coverage(px: u32, py: u32, inside: impl Fn(f32, f32) -> bool) -> f32 {
    let mut hits = 0;
    for sy in 0..SAMPLES {
        for sx in 0..SAMPLES {
            // ピクセルを SAMPLES × SAMPLES に分けた、それぞれの真ん中の点
            let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
            let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
            if inside(x, y) {
                hits += 1;
            }
        }
    }
    hits as f32 / (SAMPLES * SAMPLES) as f32
}

// --- 図形（座標は 0.0〜1.0。x は右向き、y は下向き） ---

/// 背景の角丸の四角。
fn background(x: f32, y: f32) -> bool {
    rounded_rect(x, y, 0.02, 0.02, 0.98, 0.98, 0.22)
}

/// 白い絵柄。バケツは共通で、上の部分だけ状態によって変わる。
fn glyph(state: State, x: f32, y: f32) -> bool {
    let top = match state {
        State::Watching => arrow(x, y),
        State::Paused => pause_bars(x, y),
    };
    top || bucket(x, y)
}

/// バケツ: ふち（横長の角丸）と、下がすぼまった胴（台形）。
fn bucket(x: f32, y: f32) -> bool {
    let rim = rounded_rect(x, y, 0.16, 0.52, 0.84, 0.61, 0.04);
    // 胴: 上の幅 0.22〜0.78 から、下の幅 0.30〜0.70 へ、まっすぐ細くなる
    let body = (0.58..=0.86).contains(&y) && {
        let t = (y - 0.58) / (0.86 - 0.58);
        let left = 0.22 + (0.30 - 0.22) * t;
        let right = 0.78 - (0.78 - 0.70) * t;
        (left..=right).contains(&x)
    };
    rim || body
}

/// 下向きの矢印: 軸（縦長の四角）と、頭（下向きの三角）。
fn arrow(x: f32, y: f32) -> bool {
    let shaft = (0.435..=0.565).contains(&x) && (0.10..=0.30).contains(&y);
    // 頭: y=0.26 で幅いっぱい（0.29〜0.71）、y=0.46 の先端で幅 0
    let head = (0.26..=0.46).contains(&y) && {
        let half = 0.21 * (0.46 - y) / (0.46 - 0.26);
        (x - 0.5).abs() <= half
    };
    shaft || head
}

/// 一時停止マーク（縦の棒が2本）。
fn pause_bars(x: f32, y: f32) -> bool {
    let rows = (0.10..=0.44).contains(&y);
    rows && ((0.34..=0.45).contains(&x) || (0.55..=0.66).contains(&x))
}

/// 角を半径 `r` で丸めた四角の内側か。
fn rounded_rect(x: f32, y: f32, left: f32, top: f32, right: f32, bottom: f32, r: f32) -> bool {
    if !(left..=right).contains(&x) || !(top..=bottom).contains(&y) {
        return false;
    }
    // 角の丸めの中心からの距離で判定する。角以外の場所では dx か dy が 0 になる
    let dx = (left + r - x).max(x - (right - r)).max(0.0);
    let dy = (top + r - y).max(y - (bottom - r)).max(0.0);
    dx * dx + dy * dy <= r * r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ピクセル数ぶんの_rgba_ができる() {
        assert_eq!(render(State::Watching).len(), (SIZE * SIZE * 4) as usize);
    }

    #[test]
    fn 監視中と一時停止中で絵が違う() {
        assert_ne!(render(State::Watching), render(State::Paused));
    }

    #[test]
    fn 角は透明で_真ん中は不透明() {
        let rgba = render(State::Watching);
        let alpha = |px: u32, py: u32| rgba[((py * SIZE + px) * 4 + 3) as usize];
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(SIZE / 2, SIZE / 2), 255);
    }

    #[test]
    fn tray_icon_で読み込める() {
        assert!(icon(State::Watching).is_ok());
        assert!(icon(State::Paused).is_ok());
    }
}
