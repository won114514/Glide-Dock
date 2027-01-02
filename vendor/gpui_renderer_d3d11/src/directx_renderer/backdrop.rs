//! Glide-Dock addition. Resolve a backdrop in the current D3D11 draw
//! order. Only the requested strip and its filter halo are copied.
use super::*;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_RESOURCE_MISC_GENERATE_MIPS,
};

mod pool;

#[repr(C)]
struct Instance {
    output: [f32; 4],
    source_origin: [f32; 2],
    inverse_size: [f32; 2],
    radius: f32,
    level: f32,
    corner: f32,
    displacement: f32,
    shape: [f32; 4],
    opacity: f32,
    padding: f32,
    sample_size: [f32; 2],
}

struct Strip {
    texture: ID3D11Texture2D,
    view: Option<ID3D11ShaderResourceView>,
}

impl Strip {
    fn new(device: &ID3D11Device, size: [u32; 3]) -> Result<Self> {
        let [width, height, levels] = size;
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: levels,
            ArraySize: 1,
            Format: RENDER_TARGET_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        if levels > 1 {
            desc.BindFlags |= D3D11_BIND_RENDER_TARGET.0 as u32;
            desc.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32;
        }
        let mut texture = None;
        let mut view = None;
        // SAFETY: The device creates a default-usage texture and an SRV
        // covering its mip levels. Both live in the same pool entry.
        let texture = unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("missing backdrop texture")?;
            device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
            texture
        };
        Ok(Self { texture, view })
    }
}

pub(super) struct Backdrop {
    pipeline: PipelineState<Instance>,
    strips: pool::Pool<Strip>,
}

impl Backdrop {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        Ok(Self {
            pipeline: PipelineState::new(
                device,
                "backdrop",
                ShaderModule::Backdrop,
                1,
                create_opaque_blend_state(device)?,
            )?,
            strips: pool::Pool::new(),
        })
    }

    pub(super) fn draw(
        &mut self,
        surface: &PaintSurface,
        devices: &DirectXRendererDevices,
        resources: &DirectXResources,
        globals: &DirectXGlobalElements,
    ) -> Result<()> {
        let device = &devices.device;
        let context = &devices.device_context;
        let sample = surface.bounds.intersect(&surface.content_mask.bounds);
        let left = sample.left().0.max(0.) as u32;
        let top = sample.top().0.max(0.) as u32;
        let right = sample.right().0.min(resources.viewport.Width) as u32;
        let bottom = sample.bottom().0.min(resources.viewport.Height) as u32;
        if right <= left || bottom <= top {
            return Ok(());
        }
        let (w, h) = (right - left, bottom - top);
        let radius = surface.blur_radius.0;
        let level = radius.max(1.).log2().min(w.max(h).ilog2() as f32);
        let size = pool::allocation(w, h, 1 + level.ceil() as u32);
        let source = resources
            .render_target
            .as_ref()
            .context("missing backdrop source")?;
        let strip = match self.strips.take(size) {
            Some(strip) => strip,
            None => Strip::new(device, size)?,
        };
        let view = strip.view.as_ref().context("missing backdrop view")?;
        let region = D3D11_BOX {
            left,
            top,
            right,
            bottom,
            front: 0,
            back: 1,
        };
        // SAFETY: source and destination have identical sample count and format.
        // No operation maps GPU data to the CPU. Restore the same depth view
        // before drawing so later sprites observe the original depth buffer.
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.CopySubresourceRegion(&strip.texture, 0, 0, 0, 0, source, 0, Some(&region));
            if size[2] > 1 {
                context.GenerateMips(view);
            }
            context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.render_target_view)),
                resources.depth_stencil_view.as_ref(),
            );
        }
        let b = surface.blur_output;
        let shape = surface.shape;
        let instance = Instance {
            output: [b.left().0, b.top().0, b.size.width.0, b.size.height.0],
            source_origin: [left as f32, top as f32],
            inverse_size: [1. / size[0] as f32, 1. / size[1] as f32],
            radius,
            level,
            corner: surface.corner_radius.0,
            displacement: surface.displacement.0,
            shape: [
                shape.left().0,
                shape.top().0,
                shape.size.width.0,
                shape.size.height.0,
            ],
            opacity: surface.opacity,
            padding: 0.,
            sample_size: [w as f32, h as f32],
        };
        self.pipeline.update_buffer(device, context, &[instance])?;
        self.pipeline.draw_range_with_texture(
            context,
            slice::from_ref(&strip.view),
            globals
                .batch_params_buffer
                .as_ref()
                .context("batch params missing")?,
            slice::from_ref(&globals.sampler),
            0,
            1,
        )?;
        self.strips.put(size, strip);
        Ok(())
    }
}
