//! WinRT DispatcherQueue + Smooth Gfx (WARP D2D/DWrite) + DesktopWindowTarget glass host.

use smooth_compose::{Backdrop, Gfx, Glass, GlassStyle, Layer, Shape};
use smooth_shapes::color::Palette;
use smooth_shapes::rect;
use std::mem::size_of;
use std::rc::Rc;
use windows::core::Interface;
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, RoInitialize, RoUninitialize,
    DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, RO_INIT_SINGLETHREADED,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows_numerics::Vector3;

pub struct UiRuntime {
    pub controller: DispatcherQueueController,
    pub gfx: Rc<Gfx>,
    ro_init: bool,
}

impl UiRuntime {
    pub fn new() -> Result<Self, windows::core::Error> {
        unsafe {
            let ro_init = RoInitialize(RO_INIT_SINGLETHREADED).is_ok();
            let opts = DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            };
            let controller = CreateDispatcherQueueController(opts)?;
            let gfx = Gfx::new()?;
            Ok(Self {
                controller,
                gfx,
                ro_init,
            })
        }
    }

    pub fn shutdown(self) {
        // Release all composition resources while both the dispatcher and the
        // WinRT apartment still exist. Queue shutdown itself needs a message pump.
        self.gfx.trim();
        drop(self.gfx);
        if let Ok(action) = self.controller.ShutdownQueueAsync() {
            let start = std::time::Instant::now();
            let mut msg = MSG::default();
            const STARTED: i32 = 0; // Windows.Foundation.AsyncStatus.Started
            while action.Status().is_ok_and(|s| s.0 == STARTED) && start.elapsed().as_secs() < 2 {
                unsafe {
                    if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    } else {
                        MsgWaitForMultipleObjectsEx(None, 10, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                    }
                }
            }
        }
        drop(self.controller);
        if self.ro_init {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

pub fn window_scale(hwnd: HWND) -> f32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            1.0
        } else {
            dpi as f32 / 96.0
        }
    }
}

/// Hosts a Smooth `Glass` island + Direct2D `Layer` inside a frameless Win32 HWND.
/// Uses `CreateDesktopWindowTarget(hwnd, false)` so native child HWNDs render above composition.
pub struct GlassSurface {
    pub target: DesktopWindowTarget,
    pub glass: Glass,
    pub layer: Layer,
    pub shadow_margin: f32,
    pub logical_w: f32,
    pub logical_h: f32,
    pub scale: f32,
    pub radius: f32,
    palette: std::cell::Cell<Palette>,
    gfx: Rc<Gfx>,
}

impl GlassSurface {
    pub fn attach(
        gfx: &Rc<Gfx>,
        hwnd: HWND,
        logical_w: f32,
        logical_h: f32,
        radius: f32,
        palette: &Palette,
    ) -> Result<Self, windows::core::Error> {
        let scale = window_scale(hwnd);
        let shadow_margin = (28.0 * scale).round();
        let full_w = (logical_w * scale).round() + shadow_margin * 2.0;
        let full_h = (logical_h * scale).round() + shadow_margin * 2.0;

        unsafe {
            let enable: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &enable as *const u32 as *const _,
                size_of::<u32>() as u32,
            );
            // Make background transparent for composition shadow margin
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }

        let interop: ICompositorDesktopInterop = gfx.compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let glass = Glass::new(gfx, (full_w, full_h))?;
        let style = GlassStyle::new(
            gfx,
            Backdrop::Live,
            scale,
            (if palette.dark { 0.44 } else { 0.26 }, 1.0),
            (0.0, 1.0),
        )?;
        glass.style(&style, palette)?;
        glass.move_to(
            Shape {
                rect: rect(
                    shadow_margin,
                    shadow_margin,
                    (logical_w * scale).round(),
                    (logical_h * scale).round(),
                ),
                radius: radius * scale,
            },
            None,
        )?;
        glass.show()?;

        let layer = gfx.layer()?;
        layer.visual.SetOffset(Vector3 {
            X: shadow_margin,
            Y: shadow_margin,
            Z: 0.0,
        })?;
        glass.content.Children()?.InsertAtTop(&layer.visual)?;
        target.SetRoot(&glass.root)?;

        Ok(Self {
            target,
            glass,
            layer,
            shadow_margin,
            logical_w,
            logical_h,
            scale,
            radius,
            palette: std::cell::Cell::new(*palette),
            gfx: gfx.clone(),
        })
    }

    pub fn update_palette(
        &self,
        gfx: &Rc<Gfx>,
        palette: &Palette,
    ) -> Result<(), windows::core::Error> {
        let style = GlassStyle::new(
            gfx,
            Backdrop::Live,
            self.scale,
            (if palette.dark { 0.44 } else { 0.26 }, 1.0),
            (0.0, 1.0),
        )?;
        self.palette.set(*palette);
        self.glass.style(&style, palette)
    }

    pub fn resize_for_dpi(
        &mut self,
        gfx: &Rc<Gfx>,
        new_scale: f32,
        logical_w: f32,
        logical_h: f32,
    ) -> windows::core::Result<()> {
        let margin = (28.0 * new_scale).round();
        let width = (logical_w * new_scale).round();
        let height = (logical_h * new_scale).round();
        let palette = self.palette.get();
        let style = GlassStyle::new(
            gfx,
            Backdrop::Live,
            new_scale,
            (if palette.dark { 0.44 } else { 0.26 }, 1.0),
            (0.0, 1.0),
        )?;
        self.glass
            .resize_overlay(width + margin * 2.0, height + margin * 2.0)?;
        self.glass.style(&style, &palette)?;
        self.glass.move_to(
            Shape {
                rect: rect(margin, margin, width, height),
                radius: self.radius * new_scale,
            },
            None,
        )?;
        self.layer.visual.SetOffset(Vector3 {
            X: margin,
            Y: margin,
            Z: 0.0,
        })?;
        self.shadow_margin = margin;
        self.scale = new_scale;
        self.logical_w = logical_w;
        self.logical_h = logical_h;
        Ok(())
    }

    pub fn apply_dpi(&mut self, scale: f32) -> windows::core::Result<()> {
        self.resize_for_dpi(&self.gfx.clone(), scale, self.logical_w, self.logical_h)
    }

    pub fn client_to_logical(&self, px_x: i32, px_y: i32) -> (f32, f32) {
        (
            (px_x as f32 - self.shadow_margin) / self.scale,
            (px_y as f32 - self.shadow_margin) / self.scale,
        )
    }

    pub fn total_window_px(&self) -> (i32, i32) {
        (
            ((self.logical_w * self.scale).round() + self.shadow_margin * 2.0) as i32,
            ((self.logical_h * self.scale).round() + self.shadow_margin * 2.0) as i32,
        )
    }
}

/// WM_DPICHANGED's RECT is valid only during this call. Apply it before
/// returning, including inside the native move/size message loop.
pub(crate) unsafe fn suggested_dpi(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<f32> {
    let dpi = (wp.0 & 0xffff) as u32;
    if dpi == 0 || lp.0 == 0 {
        return None;
    }
    let r = *(lp.0 as *const RECT);
    let _ = SetWindowPos(
        hwnd,
        None,
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
    Some(dpi as f32 / 96.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;

    #[test]
    fn hidden_glass_repaints_and_preserves_hit_coordinates_at_multiple_dpis() {
        let rt = UiRuntime::new().expect("WinRT compositor");
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let pal = Palette::new(true, smooth_shapes::color::rgb(0x7aa2f7), 0.5);
            let mut surface = GlassSurface::attach(&rt.gfx, hwnd, 240., 120., 16., &pal).unwrap();
            for dpi in [96, 120, 144, 192, 96] {
                let scale = dpi as f32 / 96.;
                let mut r = RECT {
                    left: 100,
                    top: 100,
                    right: 100 + (296. * scale) as i32,
                    bottom: 100 + (176. * scale) as i32,
                };
                let requested = suggested_dpi(
                    hwnd,
                    WPARAM(dpi | (dpi << 16)),
                    LPARAM(&mut r as *mut RECT as isize),
                )
                .unwrap();
                surface.apply_dpi(requested).unwrap();
                assert_eq!(
                    surface.total_window_px(),
                    (r.right - r.left, r.bottom - r.top)
                );
                assert_eq!(
                    surface.client_to_logical((48. * scale) as i32, (68. * scale) as i32),
                    (20., 40.)
                );
                surface
                    .layer
                    .paint(240., 120., surface.scale, |p| {
                        p.fill(rect(20., 40., 10., 10.), 2., pal.accent)
                    })
                    .unwrap();
                let mut actual = RECT::default();
                GetWindowRect(hwnd, &mut actual).unwrap();
                assert_eq!(actual, r);
            }
            drop(surface);
            DestroyWindow(hwnd).unwrap();
        }
        rt.shutdown();
    }
}
