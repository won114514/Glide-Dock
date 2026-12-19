//! UI-thread swap chain and DirectComposition lifetime.

use dock_render::{DockFrame, frame_allocatable};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, HMODULE, HWND, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_PRESENT_DO_NOT_WAIT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIDevice1, IDXGIDevice3,
    IDXGIFactory2, IDXGIOutput, IDXGISurface, IDXGISwapChain1, IDXGISwapChain2,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{Error, IUnknown, Interface, Result};

use super::d2d::D2dPainter;

pub(super) struct GpuSurface {
    device: ID3D11Device,
    composition: IDCompositionDevice,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    swap_chain_flags: DXGI_SWAP_CHAIN_FLAG,
    frame_latency_waitable: Option<HANDLE>,
    waitable_slot_acquired: bool,
    painter: D2dPainter,
    size: (u32, u32),
    attached: bool,
    #[cfg(debug_assertions)]
    fault: Option<TestFault>,
    #[cfg(debug_assertions)]
    submitted: bool,
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TestFault {
    Init,
    Present,
    Busy,
    BusyAlways,
}

impl GpuSurface {
    pub(super) fn new(
        hwnd: HWND,
        width: u32,
        height: u32,
        #[cfg(debug_assertions)] fault: Option<TestFault>,
    ) -> Result<Self> {
        #[cfg(debug_assertions)]
        if fault == Some(TestFault::Init) {
            return Err(Error::new(E_FAIL, "injected GPU initialization failure"));
        }
        if !frame_allocatable(width, height) {
            return Err(Error::new(
                E_FAIL,
                "GPU frame dimensions exceed safe allocation limits",
            ));
        }
        // The single UI thread owns the D3D/D2D objects. No software D3D
        // fallback: using tiny-skia directly is the supported CPU path.
        unsafe {
            let mut device = None;
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let dxgi: IDXGIDevice = device.cast()?;
            let latency: IDXGIDevice1 = dxgi.cast()?;
            latency.SetMaximumFrameLatency(2)?;
            let adapter = dxgi.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let mut description = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
                ..Default::default()
            };
            let (swap_chain, swap_chain_flags, frame_latency_waitable) = match factory
                .CreateSwapChainForComposition(&device, &description, None::<&IDXGIOutput>)
            {
                Ok(chain) => {
                    let flags =
                        DXGI_SWAP_CHAIN_FLAG(DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0);
                    let waitable = chain.cast::<IDXGISwapChain2>().ok().and_then(|chain2| {
                        let _ = chain2.SetMaximumFrameLatency(2);
                        let handle = chain2.GetFrameLatencyWaitableObject();
                        (!handle.is_invalid() && !handle.0.is_null()).then_some(handle)
                    });
                    (chain, flags, waitable)
                }
                Err(error) => {
                    tracing::debug!(%error, "waitable swap chain unavailable; falling back");
                    description.Flags = 0;
                    let chain = factory.CreateSwapChainForComposition(
                        &device,
                        &description,
                        None::<&IDXGIOutput>,
                    )?;
                    (chain, DXGI_SWAP_CHAIN_FLAG(0), None)
                }
            };
            let mut painter = D2dPainter::new(&dxgi)?;
            painter.bind(&swap_chain.GetBuffer::<IDXGISurface>(0)?)?;
            // This device does not create DComp surfaces. Keeping it separate
            // from D3D lets us detach the visual even after a D3D device loss.
            let composition: IDCompositionDevice = DCompositionCreateDevice(None::<&IDXGIDevice>)?;
            let target = composition.CreateTargetForHwnd(hwnd, true)?;
            let visual = composition.CreateVisual()?;
            visual.SetContent(&swap_chain)?;
            if let Ok(description) = adapter.GetDesc() {
                let end = description
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(description.Description.len());
                let adapter = String::from_utf16_lossy(&description.Description[..end]);
                tracing::info!(%adapter, "D3D11 hardware device created");
            }
            Ok(Self {
                device,
                composition,
                target,
                visual,
                swap_chain,
                swap_chain_flags,
                frame_latency_waitable,
                waitable_slot_acquired: false,
                painter,
                size: (width, height),
                attached: false,
                #[cfg(debug_assertions)]
                fault,
                #[cfg(debug_assertions)]
                submitted: false,
            })
        }
    }

    pub(super) fn check_device(&self) -> Result<()> {
        unsafe { self.device.GetDeviceRemovedReason() }?;
        if !unsafe { self.composition.CheckDeviceState() }?.as_bool() {
            return Err(Error::new(
                DXGI_ERROR_DEVICE_REMOVED,
                "DirectComposition device lost",
            ));
        }
        Ok(())
    }

    /// Returns `false` on submission backpressure. The caller retains the
    /// latest scene and retries on its next scheduled frame.
    pub(super) fn present(&mut self, frame: &DockFrame) -> Result<bool> {
        #[cfg(debug_assertions)]
        {
            // Check synthetic backpressure before acquiring the waitable semaphore
            // so injected faults never starve the swap chain queue.
            if self.fault == Some(TestFault::Busy) {
                self.fault = None;
                return Ok(false);
            }
            if self.fault == Some(TestFault::BusyAlways) {
                return Ok(false);
            }
        }
        if !self.waitable_slot_acquired
            && let Some(waitable) = self.frame_latency_waitable
        {
            let status = unsafe { WaitForSingleObject(waitable, 0) };
            if status == WAIT_TIMEOUT {
                return Ok(false);
            }
            self.waitable_slot_acquired = true;
        }
        let mut resized = false;
        if self.size != (frame.width, frame.height) {
            if !frame_allocatable(frame.width, frame.height) {
                return Err(Error::new(
                    E_FAIL,
                    "GPU frame dimensions exceed safe allocation limits",
                ));
            }
            self.check_device()?;
            self.painter.unbind();
            unsafe {
                self.swap_chain.ResizeBuffers(
                    0,
                    frame.width,
                    frame.height,
                    DXGI_FORMAT_UNKNOWN,
                    self.swap_chain_flags,
                )?;
                self.painter
                    .bind(&self.swap_chain.GetBuffer::<IDXGISurface>(0)?)?;
            }
            self.size = (frame.width, frame.height);
            resized = true;
        }
        self.painter.draw(frame)?;
        #[cfg(debug_assertions)]
        if self.submitted && self.fault == Some(TestFault::Present) {
            return Err(Error::new(
                DXGI_ERROR_DEVICE_REMOVED,
                "injected GPU submission failure",
            ));
        }
        // Queue the newest image for the compositor without blocking the UI
        // thread behind a full present queue or waiting for vertical blank.
        let status = unsafe { self.swap_chain.Present(0, DXGI_PRESENT_DO_NOT_WAIT) };
        if status == DXGI_ERROR_WAS_STILL_DRAWING {
            return Ok(false);
        }
        status.ok()?;
        self.waitable_slot_acquired = false;
        if resized && self.attached {
            unsafe {
                self.composition.Commit()?;
            }
        }
        #[cfg(debug_assertions)]
        {
            self.submitted = true;
        }
        Ok(true)
    }

    pub(super) fn attach(&mut self) -> Result<()> {
        if !self.attached {
            unsafe {
                self.target.SetRoot(&self.visual)?;
                self.attached = true;
                self.composition.Commit()?;
            }
        }
        Ok(())
    }

    pub(super) fn discard_textures(&mut self) {
        self.painter.discard_textures();
    }

    pub(super) fn prune_dead_textures(&mut self) {
        self.painter.prune_dead_textures();
    }

    pub(super) fn trim_deep(&mut self) {
        self.painter.trim_deep();
        if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
            unsafe {
                dxgi3.Trim();
            }
        }
    }

    pub(super) fn trim(&mut self) {
        self.painter.trim();
        if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
            unsafe {
                dxgi3.Trim();
            }
        }
    }
}

impl Drop for GpuSurface {
    fn drop(&mut self) {
        self.painter.unbind();
        if self.attached {
            unsafe {
                let _ = self.target.SetRoot(None::<&IDCompositionVisual>);
                let _ = self.visual.SetContent(None::<&IUnknown>);
                if let Err(error) = self.composition.Commit() {
                    tracing::debug!(%error, "could not commit GPU detach; releasing composition target");
                }
            }
        }
        if let Some(waitable) = self.frame_latency_waitable.take() {
            unsafe {
                let _ = CloseHandle(waitable);
            }
        }
    }
}
