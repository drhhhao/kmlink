//! 正统 3D Liquid Glass 像素级 CPU SDF 物理光学渲染引擎（零外部图形库依赖）。
//!
//! 数学管线与 `src/island.rs` 及打板规格 `设计\kmlink-3D液态玻璃\说明.md` 完全同源：
//! - 极低雾度（blur 0.6~4.2px）+ 极低染色（8%~22%）+ 分级饱和度管理；
//! - SDF 凸面圆弧折射 + 球面中心微凸放大（水滴滑块、透明水晶拨钮、激活圆珠透镜）；
//! - RGB 三通道微色散 + 陡峭拐角棱镜微虹；
//! - 左上主光源 `(-0.58, -0.81)` 驱动的对角双弧菲涅尔高光 + 椭圆曲面穹顶反光 + 4~8mm 玻璃壁厚内影与二次内折亮脊；
//! - 悬浮投影 + 贴边接触影 + 底部透光焦散光池（Transmitted Caustics）；
//! - 内凹蚀刻玻璃槽（Recessed Well，反向法线内阴 + 右下承光亮棱）。

use crate::ui::sd_rrect;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDC, ReleaseDC, SRCCOPY, SelectObject,
};

/// 统一主光源方向（左上，单位向量）。
const LX: f32 = -0.58;
const LY: f32 = -0.81;

#[inline]
fn sat(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = sat((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

/// 误差函数补（Abramowitz–Stegun 7.1.26）。
#[inline]
pub fn erfc(x: f32) -> f32 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * z);
    let y = t * (0.254_829_6 + t * (-0.284_496_74 + t * (1.421_413_8 + t * (-1.453_152 + t * 1.061_405_4)))) * (-z * z).exp();
    if x >= 0.0 { y } else { 2.0 - y }
}

/// SDF 形状高斯软影近似覆盖率。
#[inline]
pub fn soft_shadow(d: f32, sigma: f32) -> f32 {
    if sigma <= 0.05 {
        return if d < 0.0 { 1.0 } else { 0.0 };
    }
    0.5 * erfc(d / (sigma * std::f32::consts::SQRT_2))
}

/// 浮点 sRGB 帧缓冲（物理像素，0..1，行优先）。
#[derive(Clone)]
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<[f32; 3]>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, rgb: vec![[0.0; 3]; w * h] }
    }

    #[cfg(test)]
    pub fn fill(&mut self, c: [f32; 3]) {
        self.rgb.fill(c);
    }

    /// 截取屏幕矩形 `(sx, sy, w, h)`（物理像素）为浮点 sRGB 画布（供托盘面板实时折射桌面）。
    pub fn capture_screen(sx: i32, sy: i32, w: i32, h: i32) -> Option<Canvas> {
        let (wu, hu) = (w.max(1) as usize, h.max(1) as usize);
        unsafe {
            let sdc = GetDC(None);
            if sdc.is_invalid() {
                return None;
            }
            let mdc = CreateCompatibleDC(Some(sdc));
            if mdc.is_invalid() {
                ReleaseDC(None, sdc);
                return None;
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(mdc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mdc);
                ReleaseDC(None, sdc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mdc);
                ReleaseDC(None, sdc);
                return None;
            }
            let old = SelectObject(mdc, bmp.into());
            let _ = BitBlt(mdc, 0, 0, w, h, Some(sdc), sx, sy, SRCCOPY);
            let slice = std::slice::from_raw_parts(bits as *const u32, wu * hu);
            let mut rgb = Vec::with_capacity(wu * hu);
            for &p in slice {
                rgb.push([
                    ((p >> 16) & 255) as f32 / 255.0,
                    ((p >> 8) & 255) as f32 / 255.0,
                    (p & 255) as f32 / 255.0,
                ]);
            }
            SelectObject(mdc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
            ReleaseDC(None, sdc);
            Some(Canvas { w: wu, h: hu, rgb })
        }
    }
}

/// 8 档 3D 液态玻璃物理材质预设。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// T2：52px 悬浮 3D 水晶左轨
    Rail,
    /// T3：双屏 3D 厚水晶显示器体
    Screen,
    /// T3-drag：拖拽抬高 3D 厚水晶屏
    ScreenDrag,
    /// T4：舞台底盘 / 共享·连接·通用卡片
    Card,
    /// T4+：凸起高透 3D 水晶磁贴（开态）
    TileOn,
    /// T5：下沉内凹蚀刻玻璃槽（关态磁贴 / 未连接槽）
    TileOff,
    /// T5-well：内凹输入框 / 分段底槽 / 滑槽
    Well,
    /// T5-sw-on：开态内凹翡翠光槽（开关轨道）
    SwTrackOn,
    /// T5-sw-off：关态内凹冷灰玻璃槽（开关轨道）
    SwTrackOff,
    /// T6：3D 抛光玻璃按钮 / 键帽 / 步进器 / 窗控圆钮
    Btn,
    /// T6-lens：左轨 3D 透明凸面水晶激活透镜
    Lens,
    /// T6-seg-on：分段选中 3D 黑曜石光泽胶囊（浅）/ 3D 晶透白玉胶囊（深）
    SegOn,
    /// T6-emerald：主动作 3D 翡翠水晶主按钮（更新两台 / 换新 / 继续）
    BtnEmerald,
    /// T7：3D 纯水滴透明凸面透镜滑块（高透放大折射进度线）
    Drop,
    /// T7-knob：开关 3D 透明椭圆形水晶拨钮
    Knob,
    /// T8：独立悬浮 3D 水晶浮层（托盘控制中心 / 换新密钥确认卡）
    Popover,
}

/// 屏幕相接翡翠光缝的浸染方位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeamSide {
    None,
    Left,
    Right,
    Top,
    Bottom,
}

/// 单个 3D 液态玻璃元素的几何与光学修饰参数（逻辑像素）。
#[derive(Clone, Copy, Debug)]
pub struct BoxSpec {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub r: f32,
    pub tier: Tier,
    pub seam: SeamSide,
    pub caustic: bool,
    pub alpha: f32,
    pub tint_override: Option<([f32; 3], f32)>,
}

impl BoxSpec {
    pub const fn new(x: f32, y: f32, w: f32, h: f32, r: f32, tier: Tier) -> BoxSpec {
        BoxSpec { x, y, w, h, r, tier, seam: SeamSide::None, caustic: true, alpha: 1.0, tint_override: None }
    }
    pub const fn seam(mut self, s: SeamSide) -> BoxSpec {
        self.seam = s;
        self
    }
    pub const fn no_caustic(mut self) -> BoxSpec {
        self.caustic = false;
        self
    }
    pub const fn alpha(mut self, a: f32) -> BoxSpec {
        self.alpha = a;
        self
    }
    pub const fn tint(mut self, rgb: [f32; 3], a: f32) -> BoxSpec {
        self.tint_override = Some((rgb, a));
        self
    }
}

#[derive(Clone, Copy)]
struct RaisedTheme {
    tint: [f32; 3],
    alpha: f32,
    rim_base: f32,
    rim_peak: f32,
    rim_back: f32,
    sheen: f32,
    bevel_dark: f32,
    edge_dark: f32,
    sh_y: f32,
    sh_blur: f32,
    sh_a: f32,
    ct_a: f32,
    caustic: f32,
    caustic_tint: Option<[f32; 3]>,
}

#[derive(Clone, Copy)]
struct RecessedTheme {
    tint: [f32; 3],
    alpha: f32,
    in_shadow: f32,
    in_highlight: f32,
    depth: f32,
    inner_glow: Option<([f32; 3], f32)>,
}

#[derive(Clone, Copy)]
enum KindParams {
    Raised {
        blur: f32,
        sat: f32,
        refr_w: f32,
        refr_s: f32,
        dome: f32,
        chroma: f32,
        rim_w: f32,
        thick: f32,
        light: RaisedTheme,
        dark: RaisedTheme,
    },
    Recessed {
        blur: f32,
        sat: f32,
        refr_w: f32,
        refr_s: f32,
        light: RecessedTheme,
        dark: RecessedTheme,
    },
}

fn tier_params(t: Tier) -> KindParams {
    use KindParams::*;
    match t {
        Tier::Rail => Raised {
            blur: 2.6, sat: 1.14, refr_w: 16.0, refr_s: 16.0, dome: 0.16, chroma: 0.14, rim_w: 1.7, thick: 8.0,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.16, rim_base: 0.36, rim_peak: 1.0, rim_back: 0.72, sheen: 0.28, bevel_dark: 0.12, edge_dark: 0.10, sh_y: 9.0, sh_blur: 14.0, sh_a: 0.18, ct_a: 0.13, caustic: 0.28, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.065, 0.075, 0.10], alpha: 0.20, rim_base: 0.28, rim_peak: 1.0, rim_back: 0.68, sheen: 0.22, bevel_dark: 0.28, edge_dark: 0.0, sh_y: 10.0, sh_blur: 16.0, sh_a: 0.56, ct_a: 0.30, caustic: 0.24, caustic_tint: None },
        },
        Tier::Screen => Raised {
            blur: 2.2, sat: 1.16, refr_w: 18.0, refr_s: 18.0, dome: 0.16, chroma: 0.15, rim_w: 1.8, thick: 9.0,
            light: RaisedTheme { tint: [0.99, 0.995, 1.0], alpha: 0.16, rim_base: 0.38, rim_peak: 1.0, rim_back: 0.74, sheen: 0.30, bevel_dark: 0.13, edge_dark: 0.11, sh_y: 11.0, sh_blur: 16.0, sh_a: 0.20, ct_a: 0.14, caustic: 0.32, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.075, 0.088, 0.118], alpha: 0.20, rim_base: 0.30, rim_peak: 1.0, rim_back: 0.70, sheen: 0.24, bevel_dark: 0.30, edge_dark: 0.0, sh_y: 12.0, sh_blur: 18.0, sh_a: 0.60, ct_a: 0.34, caustic: 0.26, caustic_tint: None },
        },
        Tier::ScreenDrag => Raised {
            blur: 1.8, sat: 1.18, refr_w: 19.0, refr_s: 19.0, dome: 0.20, chroma: 0.16, rim_w: 2.0, thick: 9.5,
            light: RaisedTheme { tint: [0.98, 1.0, 0.99], alpha: 0.14, rim_base: 0.42, rim_peak: 1.0, rim_back: 0.76, sheen: 0.34, bevel_dark: 0.14, edge_dark: 0.11, sh_y: 16.0, sh_blur: 22.0, sh_a: 0.26, ct_a: 0.10, caustic: 0.36, caustic_tint: Some([0.22, 0.85, 0.56]) },
            dark:  RaisedTheme { tint: [0.06, 0.10, 0.11], alpha: 0.20, rim_base: 0.34, rim_peak: 1.0, rim_back: 0.74, sheen: 0.28, bevel_dark: 0.28, edge_dark: 0.0, sh_y: 18.0, sh_blur: 24.0, sh_a: 0.68, ct_a: 0.24, caustic: 0.32, caustic_tint: Some([0.18, 0.86, 0.56]) },
        },
        Tier::Card => Raised {
            blur: 3.0, sat: 1.10, refr_w: 15.0, refr_s: 13.0, dome: 0.0, chroma: 0.11, rim_w: 1.5, thick: 7.0,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.20, rim_base: 0.34, rim_peak: 0.99, rim_back: 0.64, sheen: 0.19, bevel_dark: 0.10, edge_dark: 0.09, sh_y: 6.0, sh_blur: 11.0, sh_a: 0.13, ct_a: 0.09, caustic: 0.20, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.068, 0.078, 0.106], alpha: 0.22, rim_base: 0.25, rim_peak: 0.97, rim_back: 0.60, sheen: 0.17, bevel_dark: 0.25, edge_dark: 0.0, sh_y: 8.0, sh_blur: 13.0, sh_a: 0.48, ct_a: 0.26, caustic: 0.18, caustic_tint: None },
        },
        Tier::TileOn => Raised {
            blur: 2.2, sat: 1.16, refr_w: 14.0, refr_s: 15.0, dome: 0.16, chroma: 0.13, rim_w: 1.6, thick: 7.5,
            light: RaisedTheme { tint: [0.995, 1.0, 0.998], alpha: 0.20, rim_base: 0.38, rim_peak: 1.0, rim_back: 0.70, sheen: 0.28, bevel_dark: 0.13, edge_dark: 0.10, sh_y: 8.0, sh_blur: 12.0, sh_a: 0.17, ct_a: 0.13, caustic: 0.30, caustic_tint: Some([0.42, 0.94, 0.72]) },
            dark:  RaisedTheme { tint: [0.082, 0.098, 0.128], alpha: 0.22, rim_base: 0.30, rim_peak: 1.0, rim_back: 0.66, sheen: 0.23, bevel_dark: 0.28, edge_dark: 0.0, sh_y: 9.0, sh_blur: 14.0, sh_a: 0.54, ct_a: 0.30, caustic: 0.24, caustic_tint: Some([0.24, 0.88, 0.60]) },
        },
        Tier::TileOff => Recessed {
            blur: 4.0, sat: 0.88, refr_w: 8.0, refr_s: -5.0,
            light: RecessedTheme { tint: [0.22, 0.25, 0.30], alpha: 0.08, in_shadow: 0.18, in_highlight: 0.78, depth: 8.0, inner_glow: None },
            dark:  RecessedTheme { tint: [0.015, 0.02, 0.03], alpha: 0.40, in_shadow: 0.54, in_highlight: 0.40, depth: 8.5, inner_glow: None },
        },
        Tier::Well => Recessed {
            blur: 3.4, sat: 0.92, refr_w: 6.0, refr_s: -3.5,
            light: RecessedTheme { tint: [0.18, 0.21, 0.26], alpha: 0.075, in_shadow: 0.16, in_highlight: 0.76, depth: 6.5, inner_glow: None },
            dark:  RecessedTheme { tint: [0.015, 0.02, 0.03], alpha: 0.38, in_shadow: 0.48, in_highlight: 0.38, depth: 7.0, inner_glow: None },
        },
        Tier::SwTrackOn => Recessed {
            blur: 2.6, sat: 1.15, refr_w: 6.0, refr_s: -3.5,
            light: RecessedTheme { tint: [0.06, 0.64, 0.39], alpha: 0.56, in_shadow: 0.26, in_highlight: 0.62, depth: 6.0, inner_glow: Some(([0.22, 0.94, 0.60], 0.32)) },
            dark:  RecessedTheme { tint: [0.05, 0.60, 0.37], alpha: 0.58, in_shadow: 0.40, in_highlight: 0.50, depth: 6.5, inner_glow: Some(([0.18, 0.94, 0.58], 0.36)) },
        },
        Tier::SwTrackOff => Recessed {
            blur: 3.8, sat: 0.85, refr_w: 6.0, refr_s: -3.5,
            light: RecessedTheme { tint: [0.20, 0.23, 0.28], alpha: 0.12, in_shadow: 0.20, in_highlight: 0.78, depth: 6.0, inner_glow: None },
            dark:  RecessedTheme { tint: [0.02, 0.025, 0.04], alpha: 0.44, in_shadow: 0.50, in_highlight: 0.38, depth: 6.5, inner_glow: None },
        },
        Tier::Btn => Raised {
            blur: 1.8, sat: 1.16, refr_w: 11.0, refr_s: 13.0, dome: 0.22, chroma: 0.13, rim_w: 1.6, thick: 6.5,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.22, rim_base: 0.40, rim_peak: 1.0, rim_back: 0.74, sheen: 0.34, bevel_dark: 0.13, edge_dark: 0.11, sh_y: 4.5, sh_blur: 7.5, sh_a: 0.16, ct_a: 0.13, caustic: 0.28, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.10, 0.118, 0.155], alpha: 0.22, rim_base: 0.32, rim_peak: 1.0, rim_back: 0.70, sheen: 0.28, bevel_dark: 0.28, edge_dark: 0.0, sh_y: 5.5, sh_blur: 9.0, sh_a: 0.52, ct_a: 0.30, caustic: 0.24, caustic_tint: None },
        },
        Tier::Lens => Raised {
            blur: 1.0, sat: 1.22, refr_w: 12.0, refr_s: 15.0, dome: 0.34, chroma: 0.15, rim_w: 1.7, thick: 7.0,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.22, rim_base: 0.44, rim_peak: 1.0, rim_back: 0.78, sheen: 0.40, bevel_dark: 0.14, edge_dark: 0.11, sh_y: 4.5, sh_blur: 8.5, sh_a: 0.18, ct_a: 0.14, caustic: 0.34, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.22, 0.26, 0.35], alpha: 0.24, rim_base: 0.38, rim_peak: 1.0, rim_back: 0.76, sheen: 0.34, bevel_dark: 0.26, edge_dark: 0.0, sh_y: 5.5, sh_blur: 9.5, sh_a: 0.56, ct_a: 0.32, caustic: 0.28, caustic_tint: None },
        },
        Tier::SegOn => Raised {
            blur: 1.4, sat: 1.15, refr_w: 7.0, refr_s: 7.0, dome: 0.22, chroma: 0.06, rim_w: 1.5, thick: 5.0,
            light: RaisedTheme { tint: [0.06, 0.075, 0.10], alpha: 0.86, rim_base: 0.24, rim_peak: 0.92, rim_back: 0.54, sheen: 0.28, bevel_dark: 0.34, edge_dark: 0.0, sh_y: 3.5, sh_blur: 6.5, sh_a: 0.26, ct_a: 0.20, caustic: 0.12, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.94, 0.96, 0.99], alpha: 0.88, rim_base: 0.36, rim_peak: 1.0, rim_back: 0.70, sheen: 0.34, bevel_dark: 0.14, edge_dark: 0.0, sh_y: 3.5, sh_blur: 7.5, sh_a: 0.48, ct_a: 0.26, caustic: 0.22, caustic_tint: None },
        },
        Tier::BtnEmerald => Raised {
            blur: 1.5, sat: 1.25, refr_w: 10.0, refr_s: 11.0, dome: 0.22, chroma: 0.10, rim_w: 1.6, thick: 6.0,
            light: RaisedTheme { tint: [0.05, 0.60, 0.38], alpha: 0.74, rim_base: 0.32, rim_peak: 1.0, rim_back: 0.66, sheen: 0.32, bevel_dark: 0.24, edge_dark: 0.06, sh_y: 5.0, sh_blur: 9.5, sh_a: 0.22, ct_a: 0.15, caustic: 0.34, caustic_tint: Some([0.16, 0.90, 0.55]) },
            dark:  RaisedTheme { tint: [0.07, 0.68, 0.43], alpha: 0.70, rim_base: 0.32, rim_peak: 1.0, rim_back: 0.68, sheen: 0.30, bevel_dark: 0.26, edge_dark: 0.0, sh_y: 5.5, sh_blur: 11.0, sh_a: 0.52, ct_a: 0.28, caustic: 0.34, caustic_tint: Some([0.18, 0.94, 0.60]) },
        },
        Tier::Drop => Raised {
            blur: 0.6, sat: 1.24, refr_w: 12.0, refr_s: 18.0, dome: 0.45, chroma: 0.16, rim_w: 1.6, thick: 6.0,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.10, rim_base: 0.48, rim_peak: 1.0, rim_back: 0.80, sheen: 0.46, bevel_dark: 0.14, edge_dark: 0.12, sh_y: 4.0, sh_blur: 6.5, sh_a: 0.22, ct_a: 0.18, caustic: 0.38, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.88, 0.93, 1.0], alpha: 0.14, rim_base: 0.44, rim_peak: 1.0, rim_back: 0.78, sheen: 0.42, bevel_dark: 0.22, edge_dark: 0.0, sh_y: 4.5, sh_blur: 7.5, sh_a: 0.58, ct_a: 0.34, caustic: 0.36, caustic_tint: None },
        },
        Tier::Knob => Raised {
            blur: 0.7, sat: 1.20, refr_w: 10.0, refr_s: 15.0, dome: 0.40, chroma: 0.14, rim_w: 1.5, thick: 5.5,
            light: RaisedTheme { tint: [1.0, 1.0, 1.0], alpha: 0.24, rim_base: 0.50, rim_peak: 1.0, rim_back: 0.78, sheen: 0.46, bevel_dark: 0.14, edge_dark: 0.12, sh_y: 3.0, sh_blur: 5.0, sh_a: 0.24, ct_a: 0.20, caustic: 0.36, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.92, 0.95, 1.0], alpha: 0.22, rim_base: 0.46, rim_peak: 1.0, rim_back: 0.76, sheen: 0.42, bevel_dark: 0.20, edge_dark: 0.0, sh_y: 3.5, sh_blur: 6.0, sh_a: 0.56, ct_a: 0.34, caustic: 0.32, caustic_tint: None },
        },
        Tier::Popover => Raised {
            blur: 3.2, sat: 1.48, refr_w: 20.0, refr_s: 17.0, dome: 0.06, chroma: 0.14, rim_w: 1.8, thick: 8.5,
            light: RaisedTheme { tint: [0.985, 0.99, 0.996], alpha: 0.22, rim_base: 0.36, rim_peak: 1.0, rim_back: 0.72, sheen: 0.24, bevel_dark: 0.13, edge_dark: 0.11, sh_y: 12.0, sh_blur: 20.0, sh_a: 0.22, ct_a: 0.14, caustic: 0.28, caustic_tint: None },
            dark:  RaisedTheme { tint: [0.052, 0.062, 0.086], alpha: 0.28, rim_base: 0.30, rim_peak: 1.0, rim_back: 0.68, sheen: 0.20, bevel_dark: 0.28, edge_dark: 0.0, sh_y: 14.0, sh_blur: 22.0, sh_a: 0.66, ct_a: 0.36, caustic: 0.24, caustic_tint: None },
        },
    }
}

/// 快速可分离三次盒式模糊（近似高斯模糊）。
fn box_blur_rgb(src: &[[f32; 3]], w: usize, h: usize, sigma: f32) -> Vec<[f32; 3]> {
    let mut a = src.to_vec();
    if sigma <= 0.35 || w < 2 || h < 2 {
        return a;
    }
    let r = (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    let inv = 1.0 / (2 * r + 1) as f32;
    let mut b = vec![[0.0f32; 3]; w * h];

    for _ in 0..3 {
        // 水平
        for y in 0..h {
            let row = y * w;
            let mut s = [a[row][0] * (r + 1) as f32, a[row][1] * (r + 1) as f32, a[row][2] * (r + 1) as f32];
            for i in 1..=r {
                let p = a[row + i.min(w - 1)];
                s[0] += p[0];
                s[1] += p[1];
                s[2] += p[2];
            }
            for x in 0..w {
                b[row + x] = [s[0] * inv, s[1] * inv, s[2] * inv];
                let pa = a[row + (x + r + 1).min(w - 1)];
                let ps = a[row + x.saturating_sub(r)];
                s[0] += pa[0] - ps[0];
                s[1] += pa[1] - ps[1];
                s[2] += pa[2] - ps[2];
            }
        }
        // 垂直
        for x in 0..w {
            let mut s = [b[x][0] * (r + 1) as f32, b[x][1] * (r + 1) as f32, b[x][2] * (r + 1) as f32];
            for i in 1..=r {
                let p = b[i.min(h - 1) * w + x];
                s[0] += p[0];
                s[1] += p[1];
                s[2] += p[2];
            }
            for y in 0..h {
                a[y * w + x] = [s[0] * inv, s[1] * inv, s[2] * inv];
                let pa = b[(y + r + 1).min(h - 1) * w + x];
                let ps = b[y.saturating_sub(r) * w + x];
                s[0] += pa[0] - ps[0];
                s[1] += pa[1] - ps[1];
                s[2] += pa[2] - ps[2];
            }
        }
    }
    a
}

#[inline]
fn sample_ch(buf: &[[f32; 3]], w: usize, h: usize, x: f32, y: f32, ch: usize) -> f32 {
    let cx = x.clamp(0.0, (w - 1) as f32 - 0.001).max(0.0);
    let cy = y.clamp(0.0, (h - 1) as f32 - 0.001).max(0.0);
    let x0 = cx as usize;
    let y0 = cy as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = cx - x0 as f32;
    let fy = cy - y0 as f32;
    let p00 = buf[y0 * w + x0][ch];
    let p10 = buf[y0 * w + x1][ch];
    let p01 = buf[y1 * w + x0][ch];
    let p11 = buf[y1 * w + x1][ch];
    let a = p00 + (p10 - p00) * fx;
    let b = p01 + (p11 - p01) * fx;
    a + (b - a) * fy
}

/// 在画布上叠加发光体积光柱 / 发光进度条（先于玻璃层绘制，供水滴滑块或厚水晶屏物理折射！）。
#[allow(clippy::too_many_arguments)]
pub fn paint_emissive_bar(
    c: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    rgb: [f32; 3],
    glow_r: f32,
    glow_a: f32,
    core_a: f32,
    s: f32,
) {
    let (x, y, w, h, r, gr) = (x * s, y * s, w * s, h * s, r * s, (glow_r * s).max(0.5));
    let (cx, cy, hw, hh) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
    let pad = (gr * 2.6 + 4.0).ceil();
    let x0 = (x - pad).floor().max(0.0) as usize;
    let y0 = (y - pad).floor().max(0.0) as usize;
    let x1 = ((x + w + pad).ceil() as usize).min(c.w);
    let y1 = ((y + h + pad).ceil() as usize).min(c.h);
    let min_half = hw.min(hh).max(1.0);
    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        for px in x0..x1 {
            let fx = px as f32 + 0.5;
            let d = sd_rrect(fx, fy, cx, cy, hw, hh, r);
            let core = sat(0.5 - d);
            let halo = (-((d.max(0.0) / gr).powf(1.55))).exp() * glow_a;
            if core <= 0.0 && halo <= 0.002 {
                continue;
            }
            let p = &mut c.rgb[py * c.w + px];
            for ch in 0..3 {
                p[ch] = sat(p[ch] + rgb[ch] * halo * (1.0 - p[ch] * 0.45));
            }
            if core > 0.0 && core_a > 0.0 {
                let a = core * core_a;
                let wh = sat(-d / min_half) * 0.52;
                for ch in 0..3 {
                    let cr = rgb[ch] + (1.0 - rgb[ch]) * wh;
                    p[ch] = p[ch] * (1.0 - a) + cr * a;
                }
            }
        }
    }
}

/// 在 `Canvas` 上叠加一颗发光状态圆珠（绿/琥珀/灰）。
pub fn paint_glow_dot(c: &mut Canvas, cx: f32, cy: f32, r: f32, rgb: [f32; 3], glow_r: f32, glow_a: f32, s: f32) {
    paint_emissive_bar(c, cx - r, cy - r, r * 2.0, r * 2.0, r, rgb, glow_r, glow_a, 0.96, s);
}

/// 把单个 3D 液态玻璃组件物理合成到 `Canvas`（仅处理紧致 ROI 区域，快且支持多层嵌套折射）。
pub fn render_box(c: &mut Canvas, spec: BoxSpec, dark: bool, s: f32) {
    if spec.w < 1.0 || spec.h < 1.0 || spec.alpha <= 0.002 {
        return;
    }
    let cx = (spec.x + spec.w * 0.5) * s;
    let cy = (spec.y + spec.h * 0.5) * s;
    let hw = (spec.w * 0.5) * s;
    let hh = (spec.h * 0.5) * s;
    let r = (spec.r * s).min(hw).min(hh).max(0.0);

    let params = tier_params(spec.tier);
    let (blur_s, sat_val, refr_w, refr_s_abs, sh_y, sh_blur) = match params {
        KindParams::Raised { blur, sat, refr_w, refr_s, light, dark: dk, .. } => {
            let tp = if dark { dk } else { light };
            (blur * s, sat, refr_w * s, refr_s.abs() * s, tp.sh_y * s, tp.sh_blur * s)
        }
        KindParams::Recessed { blur, sat, refr_w, refr_s, .. } => (blur * s, sat, refr_w * s, refr_s.abs() * s, 0.0, 0.0),
    };

    let pad = (14.0 * s).max(3.0 * blur_s + refr_s_abs + 4.0 * s).max(sh_y + 2.6 * sh_blur + 4.0 * s).ceil();
    let x0 = (cx - hw - pad).floor().max(0.0) as usize;
    let y0 = (cy - hh - pad).floor().max(0.0) as usize;
    let x1 = ((cx + hw + pad).ceil() as usize).min(c.w);
    let y1 = ((cy + hh + pad).ceil() as usize).min(c.h);
    let rw = x1.saturating_sub(x0);
    let rh = y1.saturating_sub(y0);
    if rw <= 2 || rh <= 2 {
        return;
    }

    // 拷贝 ROI 原始底图
    let mut reg = Vec::with_capacity(rw * rh);
    for y in 0..rh {
        let off = (y0 + y) * c.w + x0;
        reg.extend_from_slice(&c.rgb[off..off + rw]);
    }

    // 1) 极低雾度三次盒式模糊 + 2) 饱和度提亮
    let mut blurred = box_blur_rgb(&reg, rw, rh, blur_s);
    if (sat_val - 1.0).abs() > 0.005 {
        for p in &mut blurred {
            let l = p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722;
            p[0] = sat(l + (p[0] - l) * sat_val);
            p[1] = sat(l + (p[1] - l) * sat_val);
            p[2] = sat(l + (p[2] - l) * sat_val);
        }
    }

    let lcx = cx - x0 as f32;
    let lcy = cy - y0 as f32;
    let g_alpha = spec.alpha;

    match params {
        KindParams::Recessed { refr_s, light, dark: dk, .. } => {
            let tp = if dark { dk } else { light };
            let (tint, tint_a) = spec.tint_override.unwrap_or((tp.tint, tp.alpha));
            let refr_amp = refr_s * s;
            let depth_px = tp.depth * s;
            for y in 0..rh {
                let fy = y as f32 + 0.5;
                for x in 0..rw {
                    let fx = x as f32 + 0.5;
                    let d = sd_rrect(fx, fy, lcx, lcy, hw, hh, r);
                    let cover = sat(0.5 - d) * g_alpha;
                    if cover <= 0.001 {
                        continue;
                    }
                    let e = 0.5;
                    let gx = sd_rrect(fx + e, fy, lcx, lcy, hw, hh, r) - sd_rrect(fx - e, fy, lcx, lcy, hw, hh, r);
                    let gy = sd_rrect(fx, fy + e, lcx, lcy, hw, hh, r) - sd_rrect(fx, fy - e, lcx, lcy, hw, hh, r);
                    let gl = (gx * gx + gy * gy).sqrt() + 1e-6;
                    let (nx, ny) = (gx / gl, gy / gl);
                    let din = (-d).max(0.0);

                    let t = sat(1.0 - din / refr_w.max(1.0));
                    let disp = refr_amp * t * t;
                    let sx = fx - nx * disp;
                    let sy = fy - ny * disp;
                    let mut gr = sample_ch(&blurred, rw, rh, sx, sy, 0);
                    let mut gg = sample_ch(&blurred, rw, rh, sx, sy, 1);
                    let mut gb = sample_ch(&blurred, rw, rh, sx, sy, 2);

                    gr = gr * (1.0 - tint_a) + tint[0] * tint_a;
                    gg = gg * (1.0 - tint_a) + tint[1] * tint_a;
                    gb = gb * (1.0 - tint_a) + tint[2] * tint_a;

                    if let Some((ig, iga)) = tp.inner_glow {
                        let nxn = (fx - lcx) / hw.max(1.0);
                        let nyn = (fy - lcy) / hh.max(1.0);
                        let cg = (-(nxn * nxn * 0.5 + (nyn - 0.15) * (nyn - 0.15) * 1.6)).exp() * iga;
                        gr = sat(gr + (ig[0] - gr) * cg);
                        gg = sat(gg + (ig[1] - gg) * cg);
                        gb = sat(gb + (ig[2] - gb) * cg);
                    }

                    let dot = nx * LX + ny * LY;
                    let in_sh = tp.in_shadow * sat(1.0 - din / depth_px).powf(1.45) * (0.28 + 0.72 * dot.max(0.0));
                    gr *= 1.0 - in_sh;
                    gg *= 1.0 - in_sh;
                    gb *= 1.0 - in_sh;

                    let rim_band = sat(1.0 - (din - 0.75 * s).abs() / (0.85 * s));
                    let in_hi = tp.in_highlight * rim_band * (-dot).max(0.0).powf(1.35);
                    gr += (1.0 - gr) * in_hi;
                    gg += (1.0 - gg) * in_hi;
                    gb += (1.0 - gb) * in_hi;

                    let top_edge = (if dark { 0.45 } else { 0.16 }) * rim_band * dot.max(0.0);
                    gr *= 1.0 - top_edge;
                    gg *= 1.0 - top_edge;
                    gb *= 1.0 - top_edge;

                    let dst = &mut c.rgb[(y0 + y) * c.w + (x0 + x)];
                    dst[0] = dst[0] * (1.0 - cover) + gr * cover;
                    dst[1] = dst[1] * (1.0 - cover) + gg * cover;
                    dst[2] = dst[2] * (1.0 - cover) + gb * cover;
                }
            }
        }
        KindParams::Raised { refr_s, dome, chroma, rim_w, thick, light, dark: dk, .. } => {
            let tp = if dark { dk } else { light };
            let (tint, tint_a) = spec.tint_override.unwrap_or((tp.tint, tp.alpha));
            let refr_amp = refr_s * s;
            let rim_w_px = rim_w * s;
            let thick_px = thick * s;
            let sh_x = sh_y * 0.30;
            let ct_blur = 1.4 * s;
            let (ct_x, ct_y) = (0.4 * s, 1.0 * s);
            let caustic_amp = if spec.caustic { tp.caustic } else { 0.0 };
            let caustic_tint = tp.caustic_tint.unwrap_or(if dark { [0.68, 0.84, 1.0] } else { [1.0, 1.0, 1.0] });
            let cax = lcx + sh_x * 0.78;
            let cay = lcy + sh_y * 0.86 + hh * 0.52;
            let cahw = (4.0 * s).max(hw * 0.76);
            let cahh = (3.0 * s).max((hh * 0.45).min(16.0 * s));
            let (rim_r, rim_g, rim_b) = if dark { (0.92f32, 0.96f32, 1.0f32) } else { (1.0, 1.0, 1.0) };

            for y in 0..rh {
                let fy = y as f32 + 0.5;
                for x in 0..rw {
                    let fx = x as f32 + 0.5;
                    let d = sd_rrect(fx, fy, lcx, lcy, hw, hh, r);
                    let cover = sat(0.5 - d) * g_alpha;
                    let base = reg[y * rw + x];
                    let (mut br, mut bg, mut bb) = (base[0], base[1], base[2]);

                    // 外投影 + 贴边接触影 + 透光焦散光池
                    if cover < 0.999 {
                        let ds = sd_rrect(fx - sh_x, fy - sh_y, lcx, lcy, hw, hh, r);
                        let dc = sd_rrect(fx - ct_x, fy - ct_y, lcx, lcy, hw, hh, r);
                        let mut sh = (soft_shadow(ds, sh_blur) * tp.sh_a + soft_shadow(dc, ct_blur) * tp.ct_a).min(1.0);
                        if !dark && tp.edge_dark > 0.0 && d > -0.2 * s && d < 1.6 * s {
                            let ed = tp.edge_dark * sat(1.0 - (d - 0.45 * s).abs() / (0.65 * s));
                            sh = sat(sh + ed);
                        }
                        sh *= g_alpha;
                        br *= 1.0 - sh;
                        bg *= 1.0 - sh;
                        bb *= 1.0 - sh;

                        if caustic_amp > 0.0 && d > 0.0 && d < sh_y + sh_blur * 2.1 {
                            let dca = sd_rrect(fx, fy, cax, cay, cahw, cahh, cahh);
                            let pool = soft_shadow(dca, (3.5 * s).max(sh_blur * 0.58));
                            if pool > 0.004 {
                                let ca_str = pool * caustic_amp * smoothstep(0.0, 2.2 * s, d) * g_alpha;
                                if !dark {
                                    br = sat(br + (caustic_tint[0] - br * 0.45) * ca_str * 0.62);
                                    bg = sat(bg + (caustic_tint[1] - bg * 0.45) * ca_str * 0.62);
                                    bb = sat(bb + (caustic_tint[2] - bb * 0.45) * ca_str * 0.62);
                                } else {
                                    br = sat(br + caustic_tint[0] * ca_str * 0.24);
                                    bg = sat(bg + caustic_tint[1] * ca_str * 0.24);
                                    bb = sat(bb + caustic_tint[2] * ca_str * 0.24);
                                }
                            }
                        }
                    }

                    if cover <= 0.001 {
                        c.rgb[(y0 + y) * c.w + (x0 + x)] = [br, bg, bb];
                        continue;
                    }

                    // 内部 3D 光学折射 + 中心球面微放大 + 棱镜色散
                    let e = 0.5;
                    let gx = sd_rrect(fx + e, fy, lcx, lcy, hw, hh, r) - sd_rrect(fx - e, fy, lcx, lcy, hw, hh, r);
                    let gy = sd_rrect(fx, fy + e, lcx, lcy, hw, hh, r) - sd_rrect(fx, fy - e, lcx, lcy, hw, hh, r);
                    let gl = (gx * gx + gy * gy).sqrt() + 1e-6;
                    let (nx, ny) = (gx / gl, gy / gl);
                    let din = (-d).max(0.0);

                    let t = sat(1.0 - din / refr_w.max(1.0));
                    let arc_prof = 1.0 - (1.0 - t * t).max(0.0).sqrt();
                    let prof = 0.74 * arc_prof + 0.26 * t * t;
                    let edge_disp = refr_amp * prof;

                    let (mut dx_dome, mut dy_dome) = (0.0f32, 0.0f32);
                    if dome > 0.0 {
                        let rx = (fx - lcx) / hw.max(1.0);
                        let ry = (fy - lcy) / hh.max(1.0);
                        let dome_mask = (-(rx * rx + ry * ry) * 1.4).exp() * (1.0 - prof * 0.7);
                        let k = dome * hw.min(hh) * 0.26 * dome_mask;
                        dx_dome = -rx * k;
                        dy_dome = -ry * k;
                    }

                    let dot = nx * LX + ny * LY;
                    let ca_f = chroma * (0.65 + 0.55 * dot.abs());
                    let base_dx = -nx * edge_disp + dx_dome;
                    let base_dy = -ny * edge_disp + dy_dome;

                    let mut gr = sample_ch(&blurred, rw, rh, fx + base_dx * (1.0 + ca_f), fy + base_dy * (1.0 + ca_f), 0);
                    let mut gg = sample_ch(&blurred, rw, rh, fx + base_dx, fy + base_dy, 1);
                    let mut gb = sample_ch(&blurred, rw, rh, fx + base_dx * (1.0 - ca_f), fy + base_dy * (1.0 - ca_f), 2);

                    if chroma > 0.08 && prof > 0.35 {
                        let cd = ((prof - 0.35) / 0.65).powi(2) * (nx * ny).abs() * if dark { 0.16 } else { 0.11 };
                        gr = sat(gr + cd * if dot > 0.0 { 0.9 } else { 0.3 });
                        gb = sat(gb + cd * if dot < 0.0 { 0.95 } else { 0.45 });
                    }

                    // 极低雾度微染色
                    gr = gr * (1.0 - tint_a) + tint[0] * tint_a;
                    gg = gg * (1.0 - tint_a) + tint[1] * tint_a;
                    gb = gb * (1.0 - tint_a) + tint[2] * tint_a;

                    // 屏幕相接翡翠光缝浸染
                    let dist_seam = match spec.seam {
                        SeamSide::Right => Some(((lcx + hw) - fx).max(0.0)),
                        SeamSide::Left => Some((fx - (lcx - hw)).max(0.0)),
                        SeamSide::Bottom => Some(((lcy + hh) - fy).max(0.0)),
                        SeamSide::Top => Some((fy - (lcy - hh)).max(0.0)),
                        SeamSide::None => None,
                    };
                    if let Some(ds) = dist_seam {
                        let em_inf = (-ds / (16.0 * s)).exp() * if dark { 0.34 } else { 0.22 };
                        let em_rim = (-ds / (3.2 * s)).exp() * if dark { 0.48 } else { 0.32 };
                        gr = sat(gr * (1.0 - em_inf * 0.45) + 0.08 * em_inf + 0.20 * em_rim);
                        gg = sat(gg * (1.0 - em_inf * 0.25) + 0.86 * em_inf + 0.96 * em_rim);
                        gb = sat(gb * (1.0 - em_inf * 0.30) + 0.56 * em_inf + 0.68 * em_rim);
                    }

                    // 3D 壁厚内倒角暗影 + 二次内折亮脊
                    let bevel_zone = sat(1.0 - din / thick_px.max(1.0)).powf(1.6);
                    let back_face = sat(0.32 + 0.68 * (-dot).max(0.0));
                    let in_shade = tp.bevel_dark * bevel_zone * back_face;
                    gr *= 1.0 - in_shade;
                    gg *= 1.0 - in_shade;
                    gb *= 1.0 - in_shade;

                    let inner_step = (-((din - thick_px * 0.46) / (1.35 * s)).powi(2)).exp()
                        * if dark { 0.11 } else { 0.14 }
                        * (0.45 + 0.55 * dot.abs());
                    gr += (1.0 - gr) * inner_step;
                    gg += (1.0 - gg) * inner_step;
                    gb += (1.0 - gb) * inner_step;

                    // 曲面穹顶镜面高光 + 贴边内反光
                    let u_norm = (fx - lcx) / hw.max(1.0);
                    let v_norm = (fy - (lcy - hh)) / (2.0 * hh).max(1.0);
                    let meniscus_cut = (0.44 - 0.14 * (u_norm + 0.18).powi(2)).max(0.18);
                    let meniscus = tp.sheen * sat(1.0 - v_norm / meniscus_cut).powf(1.75) * (0.82 + 0.28 * sat(1.0 - (u_norm + 0.25) * 0.5));
                    let edge_glow = (if dark { 0.07 } else { 0.11 }) * sat(1.0 - din / (3.2 * s));
                    let total_sheen = sat(meniscus + edge_glow);
                    gr += (1.0 - gr) * total_sheen;
                    gg += (1.0 - gg) * total_sheen;
                    gb += (1.0 - gb) * total_sheen;

                    // 对角双弧菲涅尔高光边（左上主光弧 + 右下内全反射副弧）
                    let ang = if dot > 0.0 { dot.powf(1.85) } else { (-dot).powf(2.05) * tp.rim_back };
                    let rim_alpha = tp.rim_base + (tp.rim_peak - tp.rim_base) * ang;
                    let rim_core = sat(1.0 - (din - rim_w_px * 0.48).abs() / (rim_w_px * 0.52 + 0.45));
                    let rim_soft = (-((din - rim_w_px * 0.9) / (1.8 * s)).powi(2)).exp() * 0.28;
                    let ra = sat(rim_alpha * (rim_core + rim_soft));
                    gr = gr * (1.0 - ra) + rim_r * ra;
                    gg = gg * (1.0 - ra) + rim_g * ra;
                    gb = gb * (1.0 - ra) + rim_b * ra;

                    c.rgb[(y0 + y) * c.w + (x0 + x)] = [br * (1.0 - cover) + gr * cover, bg * (1.0 - cover) + gg * cover, bb * (1.0 - cover) + gb * cover];
                }
            }
        }
    }
}

/// 为圆角悬浮分层窗口（如托盘控制中心）计算预乘 BGRA：窗口主体 + 外投影 + 透明外缘。
pub fn pack_layered_rrect(c: &Canvas, x: f32, y: f32, w: f32, h: f32, r: f32, dark: bool, s: f32, out: &mut [u32]) {
    let (cx, cy) = ((x + w * 0.5) * s, (y + h * 0.5) * s);
    let (hw, hh, rr) = (w * 0.5 * s, h * 0.5 * s, (r * s).min(w * 0.5 * s).min(h * 0.5 * s));
    let (sh_y, sh_blur, sh_a, ct_a) = if dark { (12.0 * s, 18.0 * s, 0.58f32, 0.30f32) } else { (10.0 * s, 16.0 * s, 0.24f32, 0.14f32) };
    let sh_x = sh_y * 0.28;
    let ct_blur = 1.4 * s;
    for py in 0..c.h {
        let fy = py as f32 + 0.5;
        for px in 0..c.w {
            let fx = px as f32 + 0.5;
            let idx = py * c.w + px;
            let d = sd_rrect(fx, fy, cx, cy, hw, hh, rr);
            let cover = sat(0.5 - d);
            if cover >= 0.999 {
                let p = c.rgb[idx];
                let q = |v: f32| (sat(v) * 255.0 + 0.5) as u32;
                out[idx] = 0xFF00_0000 | q(p[0]) << 16 | q(p[1]) << 8 | q(p[2]);
            } else {
                let ds = sd_rrect(fx - sh_x, fy - sh_y, cx, cy, hw, hh, rr);
                let dc = sd_rrect(fx - 0.3 * s, fy - 0.8 * s, cx, cy, hw, hh, rr);
                let sh = (soft_shadow(ds, sh_blur) * sh_a + soft_shadow(dc, ct_blur) * ct_a).min(1.0);
                let a = sat(cover + sh * (1.0 - cover));
                if a <= 0.002 {
                    out[idx] = 0;
                } else {
                    let p = c.rgb[idx];
                    // 阴影为纯黑，只有玻璃主体贡献颜色（预乘 alpha）
                    let q = |v: f32| (sat(v).min(a) * 255.0 + 0.5) as u32;
                    let qa = (a * 255.0 + 0.5) as u32;
                    out[idx] = qa << 24 | q(p[0] * cover) << 16 | q(p[1] * cover) << 8 | q(p[2] * cover);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raised_and_recessed_stay_in_unit_range() {
        let mut c = Canvas::new(120, 80);
        for y in 0..c.h {
            for x in 0..c.w {
                let v = (x + y) as f32 / (c.w + c.h) as f32;
                c.rgb[y * c.w + x] = [v, v * 0.9, v * 0.8];
            }
        }
        render_box(&mut c, BoxSpec::new(10.0, 10.0, 44.0, 44.0, 12.0, Tier::TileOn), false, 1.0);
        render_box(&mut c, BoxSpec::new(62.0, 10.0, 44.0, 44.0, 12.0, Tier::TileOff), true, 1.0);
        paint_emissive_bar(&mut c, 56.0, 12.0, 3.0, 40.0, 1.5, [0.1, 0.9, 0.5], 6.0, 0.4, 0.9, 1.0);
        for p in &c.rgb {
            assert!(p[0].is_finite() && p[1].is_finite() && p[2].is_finite());
            assert!((0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1]) && (0.0..=1.0).contains(&p[2]));
        }
    }

    #[test]
    fn dual_arc_fresnel_brightens_rim() {
        let mut c = Canvas::new(100, 100);
        c.fill([0.1, 0.12, 0.16]);
        let before = c.rgb[20 * 100 + 50][0];
        render_box(&mut c, BoxSpec::new(20.0, 20.0, 60.0, 60.0, 16.0, Tier::Btn), true, 1.0);
        let top_rim = c.rgb[20 * 100 + 50][0];
        let bot_rim = c.rgb[79 * 100 + 50][0];
        assert!(top_rim > before + 0.25, "top rim should catch primary Fresnel light: {top_rim} vs {before}");
        assert!(bot_rim > before + 0.10, "bottom rim should catch opposing internal reflection: {bot_rim} vs {before}");
    }
}
