//! Direct3D 11 device shared by capture and the hardware encoder, and the
//! video-processor stage that scales, letterboxes, and converts BGRA capture
//! frames to NV12 encoder input without leaving the GPU.
use crate::capture::fit_letterbox;
use ::windows::core::{Interface, Result};
use ::windows::Win32::Foundation::{HMODULE, RECT};
use ::windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use ::windows::Win32::Graphics::Direct3D11::*;
use ::windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use ::windows::Win32::Graphics::Dxgi::IDXGIDevice;
use ::windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use std::time::{Duration, Instant};

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

// SAFETY: the device is free-threaded, and the immediate context is made
// thread-safe with `SetMultithreadProtected(true)` at creation; the DXGI device
// manager serializes access itself.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

/// One device for the whole process: capture, encoders, and the live preview
/// share textures without copies through the CPU.
pub fn shared() -> std::result::Result<std::sync::Arc<Gpu>, String> {
    static SHARED: std::sync::OnceLock<std::result::Result<std::sync::Arc<Gpu>, String>> =
        std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            Gpu::create()
                .map(std::sync::Arc::new)
                .map_err(|e| format!("Direct3D 11 is unavailable: {e}"))
        })
        .clone()
}

impl Gpu {
    fn create() -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or_else(::windows::core::Error::empty)?;
            let context = context.ok_or_else(::windows::core::Error::empty)?;
            // The encoder uses the device from its own threads.
            let _ = device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(::windows::core::Error::empty)?;
            manager.ResetDevice(&device, token)?;
            Ok(Self {
                device,
                context,
                manager,
            })
        }
    }

    /// Ask the GPU scheduler to run this device's few, tiny jobs promptly even
    /// when a game keeps the GPU full. Best effort.
    pub fn prioritize(&self, prioritized: bool) {
        if let Ok(device) = self.device.cast::<IDXGIDevice>() {
            // 7 is the highest relative priority; 0 is the default.
            let _ = unsafe { device.SetGPUThreadPriority(if prioritized { 7 } else { 0 }) };
        }
    }

    pub fn texture(&self, width: u32, height: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        create_texture(&self.device, width, height, format)
    }
}

fn create_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    texture.ok_or_else(::windows::core::Error::empty)
}

/// BGRA capture frame → pool of NV12 output textures at the recording size.
/// Rebuilt whenever the source size changes (a resized window).
pub struct Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    source_size: (u32, u32),
    outputs: Vec<Output>,
    output_size: (u32, u32),
}

/// Output textures made up front. Making one can block for tens of
/// milliseconds while a game keeps the GPU full.
const OUTPUTS: usize = 12;

/// The most to grow to if the encoder holds on to all of them.
const MAX_OUTPUTS: usize = 40;

/// How long to wait for the encoder before growing.
const OUTPUT_WAIT: Duration = Duration::from_millis(50);

struct Output {
    texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    /// References to `texture` when nothing outside the pool uses it.
    idle_references: u32,
}

impl Output {
    fn new(
        gpu_device: &ID3D11Device,
        video_device: &ID3D11VideoDevice,
        enumerator: &ID3D11VideoProcessorEnumerator,
        (width, height): (u32, u32),
    ) -> Result<Self> {
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let texture = create_texture(gpu_device, width, height, DXGI_FORMAT_NV12)?;
        let mut view = None;
        unsafe {
            video_device.CreateVideoProcessorOutputView(
                &texture,
                enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        Ok(Self {
            idle_references: references(&texture),
            view: view.ok_or_else(::windows::core::Error::empty)?,
            texture,
        })
    }

    /// The recorder or an encoder sample still holds the picture.
    fn in_use(&self) -> bool {
        references(&self.texture) > self.idle_references
    }
}

fn references(texture: &ID3D11Texture2D) -> u32 {
    let raw = texture.clone().into_raw();
    // SAFETY: gives back the reference `clone` added. Release returns the
    // remaining count.
    unsafe {
        let vtable = *(raw as *const *const ::windows::core::IUnknown_Vtbl);
        ((*vtable).Release)(raw)
    }
}

impl Converter {
    pub fn new(
        gpu: &Gpu,
        source_size: (u32, u32),
        output_size: (u32, u32),
        fps: u32,
    ) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = gpu.device.cast()?;
            let video_context: ID3D11VideoContext = gpu.context.cast()?;
            let rate = DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: source_size.0,
                InputHeight: source_size.1,
                OutputFrameRate: rate,
                OutputWidth: output_size.0,
                OutputHeight: output_size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            let outputs = (0..OUTPUTS)
                .map(|_| Output::new(&gpu.device, &video_device, &enumerator, output_size))
                .collect::<Result<Vec<_>>>()?;

            // Full-range RGB in, BT.709 limited-range YUV out, black bars.
            let input_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            // YCbCr_Matrix = 1 (BT.709), Nominal_Range = 1 (16-235).
            let output_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &input_space);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &output_space);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: 0.0,
                        G: 0.0,
                        B: 0.0,
                        A: 1.0,
                    },
                },
            };
            video_context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            Ok(Self {
                video_device,
                video_context,
                enumerator,
                processor,
                source_size,
                outputs,
                output_size,
            })
        }
    }

    /// An output texture the encoder is done with. While the recorder catches
    /// up after a stall many are in flight, and reusing one too early would put
    /// a later picture in an earlier frame.
    fn free_output(&mut self) -> Result<usize> {
        let began = Instant::now();
        loop {
            if let Some(index) = self.outputs.iter().position(|output| !output.in_use()) {
                return Ok(index);
            }
            if self.outputs.len() < MAX_OUTPUTS && began.elapsed() >= OUTPUT_WAIT {
                let device: ID3D11Device = self.video_device.cast()?;
                self.outputs.push(Output::new(
                    &device,
                    &self.video_device,
                    &self.enumerator,
                    self.output_size,
                )?);
                return Ok(self.outputs.len() - 1);
            }
            // The encoder releases one as soon as it finishes a frame.
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn source_size(&self) -> (u32, u32) {
        self.source_size
    }

    /// Render `source` (of `source_size`) into the next output texture, in one
    /// GPU pass straight from the capture buffer. `content` is the part holding
    /// the picture: a window's frame can be smaller than the capture buffer
    /// until the pool is recreated.
    pub fn convert(
        &mut self,
        source: &ID3D11Texture2D,
        content: (u32, u32),
    ) -> Result<ID3D11Texture2D> {
        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut input_view = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                source,
                &self.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;
        }
        let input_view = input_view.ok_or_else(::windows::core::Error::empty)?;
        let output = self.free_output()?;
        let (texture, view) = (&self.outputs[output].texture, &self.outputs[output].view);
        let (content_w, content_h) = (
            content.0.clamp(1, self.source_size.0),
            content.1.clamp(1, self.source_size.1),
        );
        let fit = fit_letterbox(content_w, content_h, self.output_size.0, self.output_size.1);
        let source_rect = RECT {
            left: 0,
            top: 0,
            right: content_w as i32,
            bottom: content_h as i32,
        };
        let dest_rect = RECT {
            left: fit.x,
            top: fit.y,
            right: fit.x + fit.width as i32,
            bottom: fit.y + fit.height as i32,
        };
        unsafe {
            self.video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&source_rect),
            );
            self.video_context.VideoProcessorSetStreamDestRect(
                &self.processor,
                0,
                true,
                Some(&dest_rect),
            );
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let streams = [stream];
            let result = self
                .video_context
                .VideoProcessorBlt(&self.processor, view, 0, &streams);
            // Release the input view reference the stream descriptor holds.
            let [mut stream] = streams;
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
        }
        Ok(texture.clone())
    }
}
