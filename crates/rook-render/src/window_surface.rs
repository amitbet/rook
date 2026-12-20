//! The renderer owns a window's surface as it owns its device, so apps
//! never touch the GPU API.

use rook_platform::time::Instant;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::{Camera, RenderError, Renderer};

#[derive(Debug)]
pub struct WindowSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// The format the frame is drawn through: the surface's own, or an
    /// sRGB view of it ([`WindowSurface::create`]).
    view_format: wgpu::TextureFormat,
    renderer: Renderer,
    /// Why the device was lost, once it has been (the GPU reset, the
    /// driver updated, a browser dropped the device): set from wgpu's
    /// callback.
    lost: Arc<Mutex<Option<String>>>,
    /// Frames in a row with no image to draw into.
    misses: u32,
    presented: bool,
}

/// Frames in a row without an image to draw into before the surface
/// counts as [`WindowSurface::broken`]: a resize or a minimized window
/// misses a few; a surface that never recovers misses every one.
const MAX_MISSES: u32 = 120;

fn present_mode(vsync: bool) -> wgpu::PresentMode {
    if vsync {
        wgpu::PresentMode::AutoVsync
    } else {
        wgpu::PresentMode::AutoNoVsync
    }
}

impl WindowSurface {
    /// A surface drawing into `window`, waiting for the GPU device.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn new(
        window: impl Into<wgpu::SurfaceTarget<'static>>,
        width: u32,
        height: u32,
        vsync: bool,
    ) -> Result<Self, RenderError> {
        pollster::block_on(Self::create(window, width, height, vsync))
    }

    /// A surface drawing into `window` (a canvas, in a browser), once the
    /// GPU device is there: a browser hands out its adapter and device
    /// later, and its page can't block waiting for them. `width` by
    /// `height` is fitted to the device's largest texture
    /// ([`fit_texture`]); [`size`](Self::size) says what it came to.
    pub async fn create(
        window: impl Into<wgpu::SurfaceTarget<'static>>,
        width: u32,
        height: u32,
        vsync: bool,
    ) -> Result<Self, RenderError> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance
            .create_surface(window)
            .map_err(|e| RenderError::Surface(e.to_string()))?;
        let adapter = crate::renderer::request_adapter(&instance, Some(&surface)).await?;
        let (device, queue) = adapter
            .request_device(&Renderer::device_descriptor(&adapter))
            .await
            .map_err(|e| RenderError::Device(e.to_string()))?;
        // Clamped before the first configure: a surface larger than the
        // device's largest texture is a validation error, and on the web a
        // canvas on a large, dense display can be.
        let (width, height) = fit_texture(width, height, device.limits().max_texture_dimension_2d);
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| RenderError::Surface("not supported by the adapter".into()))?;
        let caps = surface.get_capabilities(&adapter);
        if let Some(srgb) = caps.formats.iter().find(|f| f.is_srgb()) {
            config.format = *srgb;
        }
        // The tonemap writes linear color for the target to encode as
        // sRGB. A browser's canvas has no sRGB format (WebGPU offers
        // bgra8unorm and rgba8unorm), but takes an sRGB view of one, so
        // the frame draws through that: drawn into the plain format it
        // would come out too dark.
        let view_format = config.format.add_srgb_suffix();
        if view_format != config.format {
            config.view_formats = vec![view_format];
        }
        config.present_mode = present_mode(vsync);
        // One frame queued, not wgpu's default two: at the display's rate
        // each frame waits for the screen before it starts, so it shows the
        // mouse as it is then, rather than two or three refreshes late.
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);
        let lost = Arc::new(Mutex::new(None));
        {
            let lost = lost.clone();
            device.set_device_lost_callback(move |reason, message| {
                *lost.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(format!("{reason:?}: {message}"));
            });
        }
        let mut renderer = Renderer::new(&adapter, device, queue, view_format);
        renderer.size_targets(config.width, config.height);
        Ok(Self {
            surface,
            view_format,
            lost,
            misses: 0,
            config,
            renderer,
            presented: false,
        })
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    pub fn renderer_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }

    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The widest or tallest this surface can be: the device's largest
    /// texture.
    pub fn max_size(&self) -> u32 {
        self.renderer.device.limits().max_texture_dimension_2d
    }

    /// Destroy the GPU device, as a GPU reset would: [`broken`](Self::broken)
    /// says so from then on. For testing an app's recovery.
    pub fn lose_device(&self) {
        self.renderer.device.destroy();
    }

    pub fn presented(&self) -> bool {
        self.presented
    }

    pub fn set_vsync(&mut self, vsync: bool) {
        self.config.present_mode = present_mode(vsync);
        self.surface.configure(&self.renderer.device, &self.config);
    }

    /// False for a size there's nothing to draw into (a minimized window).
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.renderer.device, &self.config);
        self.renderer.size_targets(width, height);
        true
    }

    /// `None` when the surface had to be set up again.
    fn next_frame(&mut self) -> Option<wgpu::SurfaceTexture> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.misses = 0;
                Some(t)
            }
            _ => {
                self.misses += 1;
                self.surface.configure(&self.renderer.device, &self.config);
                None
            }
        }
    }

    /// Why this surface can't draw any more, if it can't: its device was
    /// lost, or it has had no image to draw into for [`MAX_MISSES`] frames
    /// in a row. The app makes a new one (or says so); this one only
    /// keeps trying to set itself up again.
    pub fn broken(&self) -> Option<String> {
        if let Some(why) = self
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Some(format!("the GPU device was lost ({why})"));
        }
        (self.misses >= MAX_MISSES)
            .then(|| format!("no image to draw into for {} frames", self.misses))
    }

    /// How long it waited for the display to free an image, which isn't
    /// the frame's cost.
    pub fn draw(&mut self, camera: &Camera, clock: f64, pre_present: impl FnOnce()) -> Duration {
        self.presented = false;
        let asked = Instant::now();
        let Some(frame) = self.next_frame() else {
            self.renderer.submit_undrawn();
            return asked.elapsed();
        };
        let display = asked.elapsed();
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.view_format),
            ..Default::default()
        });
        // Wrapped so the shader's sines stay precise in long sessions.
        self.renderer.set_time((clock % 3600.0) as f32);
        let (width, height) = (self.config.width, self.config.height);
        self.renderer.render(&view, width, height, camera);
        pre_present();
        self.renderer.queue.present(frame);
        self.presented = true;
        display
    }
}

/// The size to draw a surface `width` by `height` at when the GPU's
/// textures can be at most `max` on a side: shrunk in proportion to fit
/// (and a browser stretches a canvas back), never to 0.
pub fn fit_texture(width: u32, height: u32, max: u32) -> (u32, u32) {
    let (width, height) = (width.max(1), height.max(1));
    let longest = width.max(height);
    if longest <= max {
        return (width, height);
    }
    let scale = f64::from(max) / f64::from(longest);
    let shrink = |n: u32| ((f64::from(n) * scale).floor() as u32).clamp(1, max);
    (shrink(width), shrink(height))
}

#[cfg(test)]
mod fit_tests {
    use super::fit_texture;

    #[test]
    fn fits_the_gpu() {
        assert_eq!(fit_texture(1920, 1080, 8192), (1920, 1080));
        assert_eq!(fit_texture(16384, 4096, 8192), (8192, 2048));
        assert_eq!(fit_texture(0, 0, 8192), (1, 1));
        assert_eq!(fit_texture(100_000, 1, 8192), (8192, 1));
    }
}
