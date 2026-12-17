use bytemuck::{Pod, Zeroable};
use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{self, Action, Pipeline, Primitive, Shader, Viewport};
use iced::{Element, Event, Length, Rectangle};
use media_core::ColorSpace;
use media_engine::Yuv420Frame;
use std::sync::Arc;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
struct YuvUniforms {
    rect_min: [f32; 2],
    rect_size: [f32; 2],
    color_matrix: u32,
    has_frame: u32,
    target_is_srgb: u32,
    is_full_range: u32,
}

#[derive(Debug, Clone)]
pub struct VideoViewport<Message> {
    frame: Option<Arc<Yuv420Frame>>,
    on_click: Message,
}

impl<Message: Clone + 'static> VideoViewport<Message> {
    pub fn view(frame: Option<Arc<Yuv420Frame>>, on_click: Message) -> Element<'static, Message> {
        Shader::new(Self { frame, on_click })
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

impl<Message: Clone + 'static> shader::Program<Message> for VideoViewport<Message> {
    type State = ();
    type Primitive = YuvPrimitive;

    fn update(
        &self,
        _state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && cursor.is_over(bounds)
        {
            return Some(Action::publish(self.on_click.clone()).and_capture());
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        YuvPrimitive {
            frame: self.frame.clone(),
            bounds_aspect: if bounds.width > 1.0 && bounds.height > 1.0 {
                bounds.width / bounds.height
            } else {
                16.0 / 9.0
            },
        }
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) && self.frame.is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

#[derive(Debug)]
pub struct YuvPrimitive {
    frame: Option<Arc<Yuv420Frame>>,
    bounds_aspect: f32,
}

pub struct YuvPipeline {
    render_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    y_texture: wgpu::Texture,
    u_texture: wgpu::Texture,
    v_texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    tex_width: u32,
    tex_height: u32,
    last_uploaded_generation: u64,
    last_uniforms: Option<YuvUniforms>,
    target_is_srgb: u32,
}

impl YuvPipeline {
    fn write_uniforms_if_changed(&mut self, queue: &wgpu::Queue, uniforms: YuvUniforms) {
        if self.last_uniforms != Some(uniforms) {
            queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
            self.last_uniforms = Some(uniforms);
        }
    }

    fn resize_textures(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let (y_tex, u_tex, v_tex) = create_yuv_textures(device, width, height);
        self.bind_group = create_yuv_bind_group(
            device,
            &self.bind_group_layout,
            &self.uniform_buffer,
            &self.sampler,
            &y_tex,
            &u_tex,
            &v_tex,
        );
        self.y_texture = y_tex;
        self.u_texture = u_tex;
        self.v_texture = v_tex;
        self.tex_width = width;
        self.tex_height = height;
        self.last_uploaded_generation = 0;
    }

    fn clear_frame_uniforms(&mut self, queue: &wgpu::Queue) {
        self.last_uploaded_generation = 0;
        let uniforms = YuvUniforms {
            rect_min: [0.0, 0.0],
            rect_size: [1.0, 1.0],
            color_matrix: 0,
            has_frame: 0,
            target_is_srgb: self.target_is_srgb,
            is_full_range: 0,
        };
        self.write_uniforms_if_changed(queue, uniforms);
    }
}

impl Pipeline for YuvPipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("snipmux_yuv420p_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("yuv_shader.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("snipmux_yuv_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                plane_texture_entry(2),
                plane_texture_entry(3),
                plane_texture_entry(4),
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("snipmux_yuv_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("snipmux_yuv_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("snipmux_yuv_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let target_is_srgb = u32::from(format.is_srgb());
        let initial_uniforms = YuvUniforms {
            rect_min: [0.0, 0.0],
            rect_size: [1.0, 1.0],
            color_matrix: 0,
            has_frame: 0,
            target_is_srgb,
            is_full_range: 0,
        };
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("snipmux_yuv_uniforms"),
            size: std::mem::size_of::<YuvUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buffer, 0, bytemuck::bytes_of(&initial_uniforms));

        let (y_texture, u_texture, v_texture) = create_yuv_textures(device, 2, 2);
        let bind_group = create_yuv_bind_group(
            device,
            &bind_group_layout,
            &uniform_buffer,
            &sampler,
            &y_texture,
            &u_texture,
            &v_texture,
        );

        Self {
            render_pipeline,
            bind_group_layout,
            sampler,
            uniform_buffer,
            y_texture,
            u_texture,
            v_texture,
            bind_group,
            tex_width: 2,
            tex_height: 2,
            last_uploaded_generation: 0,
            last_uniforms: Some(initial_uniforms),
            target_is_srgb,
        }
    }
}

impl Primitive for YuvPrimitive {
    type Pipeline = YuvPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }

        let Some(ref frame) = self.frame else {
            if pipeline.tex_width > 2 || pipeline.tex_height > 2 {
                pipeline.resize_textures(device, 2, 2);
            }
            pipeline.clear_frame_uniforms(queue);
            return;
        };

        let max_dim = device.limits().max_texture_dimension_2d;
        if frame.width < 2 || frame.height < 2 || frame.width > max_dim || frame.height > max_dim {
            pipeline.clear_frame_uniforms(queue);
            return;
        }

        if frame.width != pipeline.tex_width || frame.height != pipeline.tex_height {
            pipeline.resize_textures(device, frame.width, frame.height);
        }

        if frame.generation != pipeline.last_uploaded_generation || frame.generation == 0 {
            let cw = frame.width.div_ceil(2);
            let ch = frame.height.div_ceil(2);
            let y_ok = write_plane(
                queue,
                &pipeline.y_texture,
                frame.y_plane(),
                frame.width,
                frame.height,
            );
            let u_ok = write_plane(queue, &pipeline.u_texture, frame.u_plane(), cw, ch);
            let v_ok = write_plane(queue, &pipeline.v_texture, frame.v_plane(), cw, ch);
            if !(y_ok && u_ok && v_ok) {
                pipeline.clear_frame_uniforms(queue);
                return;
            }
            pipeline.last_uploaded_generation = frame.generation;
        }

        let frame_aspect = frame.width as f32 / frame.height.max(1) as f32;
        let (rect_min, rect_size) = compute_letterbox_uv(self.bounds_aspect, frame_aspect);
        let uniforms = YuvUniforms {
            rect_min,
            rect_size,
            color_matrix: match frame.color_space {
                ColorSpace::Bt709 => 0,
                ColorSpace::Bt601 => 1,
                ColorSpace::Bt2020 => 2,
            },
            has_frame: 1,
            target_is_srgb: pipeline.target_is_srgb,
            is_full_range: u32::from(frame.is_full_range),
        };
        pipeline.write_uniforms_if_changed(queue, uniforms);
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        render_pass.set_pipeline(&pipeline.render_pipeline);
        render_pass.set_bind_group(0, &pipeline.bind_group, &[]);
        render_pass.draw(0..3, 0..1);
        true
    }
}

fn compute_letterbox_uv(viewport_aspect: f32, frame_aspect: f32) -> ([f32; 2], [f32; 2]) {
    if !viewport_aspect.is_finite()
        || !frame_aspect.is_finite()
        || viewport_aspect <= 0.0
        || frame_aspect <= 0.0
    {
        return ([0.0, 0.0], [1.0, 1.0]);
    }
    if frame_aspect > viewport_aspect {
        let h = (viewport_aspect / frame_aspect).clamp(1e-4, 1.0);
        ([0.0, (1.0 - h) * 0.5], [1.0, h])
    } else {
        let w = (frame_aspect / viewport_aspect).clamp(1e-4, 1.0);
        ([(1.0 - w) * 0.5, 0.0], [w, 1.0])
    }
}

fn plane_texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn create_plane_texture(device: &wgpu::Device, label: &str, w: u32, h: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: w.max(1),
            height: h.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn create_yuv_textures(
    device: &wgpu::Device,
    w: u32,
    h: u32,
) -> (wgpu::Texture, wgpu::Texture, wgpu::Texture) {
    let cw = w.div_ceil(2).max(1);
    let ch = h.div_ceil(2).max(1);
    let y = create_plane_texture(device, "snipmux_y_plane", w, h);
    let u = create_plane_texture(device, "snipmux_u_plane", cw, ch);
    let v = create_plane_texture(device, "snipmux_v_plane", cw, ch);
    (y, u, v)
}

fn create_yuv_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform_buffer: &wgpu::Buffer,
    sampler: &wgpu::Sampler,
    y_tex: &wgpu::Texture,
    u_tex: &wgpu::Texture,
    v_tex: &wgpu::Texture,
) -> wgpu::BindGroup {
    let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let u_view = u_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let v_view = v_tex.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("snipmux_yuv_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&y_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&u_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&v_view),
            },
        ],
    })
}

fn write_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    width: u32,
    height: u32,
) -> bool {
    let Some(expected) = (width as usize).checked_mul(height as usize) else {
        return false;
    };
    if data.len() < expected || width == 0 || height == 0 {
        return false;
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &data[..expected],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    true
}
