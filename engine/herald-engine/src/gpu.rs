//! SDL_GPU renderer: instanced draws of the visible block ranges of a persistent sprite buffer
//! (depth-tested, depth-written), then the translucent list blended on top.

use std::ffi::{CStr, CString};
use std::ptr::{null, null_mut};

use anyhow::{Result, anyhow, bail};
use bytemuck::{Pod, Zeroable};
use sdl3_sys::everything::*;
use uo_assets::Hues;

use crate::atlas::{PAGE, Upload};
use crate::shader::{self, wgsl_to_msl};
use crate::sprites::GpuSprite;

const SPRITE_WGSL: &str = include_str!("shaders/sprite.wgsl");

/// Mirrors `Camera` in sprite.wgsl.
/// Size must be a multiple of 16 — Metal rejects / faults on non-aligned uniform pushes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct CameraUniform {
    pub origin: [f32; 2],
    pub viewport: [f32; 2],
    pub diag: i32,
    pub depth_scale: f32,
    pub season: f32,
    pub weather: f32,
    pub hour: f32,
    /// Elapsed seconds, atmosphere + grass wind.
    pub time: f32,
    /// Up to two character feet in grass UV space (screen_px / 22).
    pub feet0: [f32; 2],
    pub feet1: [f32; 2],
    /// 0 = normal land; 1 = grass-blade overlay pass (after mobiles).
    pub grass_overlay: f32,
    /// Shared sea corner lift (px) — cliff FS melts fragments below this plane.
    pub sea_lift: f32,
    /// One screen-Y waterline for wet cliffs (median shore diagonal).
    pub shore_waist: f32,
    pub _pad_sw: f32,
    /// Framebuffer size in pixels — water UV from frag must scale by viewport/fb (zoom-safe).
    pub fb_size: [f32; 2],
    /// xy: part of the shadow mask texture this frame draws into (uv scale); set by the renderer.
    /// Also pads the struct to a 16-byte multiple (Metal rejects / misaligns otherwise).
    pub mask: [f32; 4],
}

/// The shadow mask is half the framebuffer. R: ground the sun cannot reach, G: contact shade
/// (RGBA8 — R8G8 is not a reliable Metal color target).
const MASK_FORMAT: SDL_GPUTextureFormat = SDL_GPU_TEXTUREFORMAT_R8G8B8A8_UNORM;

pub fn sdl_error() -> anyhow::Error {
    anyhow!("SDL: {}", unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy())
}

fn check<T>(p: *mut T) -> Result<*mut T> {
    if p.is_null() { Err(sdl_error()) } else { Ok(p) }
}

fn gpu_driver_name(device: *mut SDL_GPUDevice) -> String {
    unsafe {
        let p = SDL_GetGPUDeviceDriver(device);
        if p.is_null() {
            "unknown".into()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// Prefer the Metal backend (MSL shaders). Falls back to any MSL device if the named driver fails.
fn create_metal_device() -> Result<*mut SDL_GPUDevice> {
    unsafe {
        let props = SDL_CreateProperties();
        if props.0 != 0 {
            SDL_SetBooleanProperty(props, SDL_PROP_GPU_DEVICE_CREATE_SHADERS_MSL_BOOLEAN, true);
            SDL_SetBooleanProperty(props, SDL_PROP_GPU_DEVICE_CREATE_DEBUGMODE_BOOLEAN, cfg!(debug_assertions));
            #[cfg(target_os = "macos")]
            SDL_SetStringProperty(props, SDL_PROP_GPU_DEVICE_CREATE_NAME_STRING, c"metal".as_ptr());
            let device = SDL_CreateGPUDeviceWithProperties(props);
            SDL_DestroyProperties(props);
            if !device.is_null() {
                return Ok(device);
            }
        }
        check(SDL_CreateGPUDevice(SDL_GPU_SHADERFORMAT_MSL, cfg!(debug_assertions), null()))
    }
}

pub struct Renderer {
    pub device: *mut SDL_GPUDevice,
    window: *mut SDL_Window,
    pipeline: *mut SDL_GPUGraphicsPipeline,
    mobile_pipeline: *mut SDL_GPUGraphicsPipeline,
    translucent_pipeline: *mut SDL_GPUGraphicsPipeline,
    overlay_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Walker foot ovals on yard/meadow only (stencil rejects roof/wall/floor/water).
    shadow_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Walker foot ovals on elevated floors / pier boards (stencil == 4).
    shadow_foot_floor_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// After land: stencil=1 on visible meadow (depth-tested, no color).
    grass_mark_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// After mobiles: blade alpha where stencil==1 (depth off → covers walkers, skips water).
    grass_blade_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Stencil replace mark (ref set by caller: 2=roof, 4=interior/pier floor).
    roof_mark_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Sets stencil bit 0x80 on visible wall / trunk texels so outdoor shadows stay on the ground.
    wall_mark_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Outdoor shadows, step 1: caster coverage into the off-screen `mask` (max blend).
    shadow_mask_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Stamps stencil bit 0x10 on visible water texels.
    water_mark_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Outdoor shadows, step 2: the blurred mask over the screen, plain ground only (stencil 0/1).
    shadow_apply_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Deck pads on water mark bit 0x10 (drawn early, before floors).
    shadow_water_pipeline: *mut SDL_GPUGraphicsPipeline,
    /// Soft column feet on water mark 0x10 (early, before boards segment them).
    shadow_column_pipeline: *mut SDL_GPUGraphicsPipeline,
    depth_format: SDL_GPUTextureFormat,
    atlas: *mut SDL_GPUTexture,
    /// Relief maps of statics, same layout as `atlas`.
    relief: *mut SDL_GPUTexture,
    hues: *mut SDL_GPUTexture,
    sampler: *mut SDL_GPUSampler,
    /// Bilinear, for the shadow mask.
    linear_sampler: *mut SDL_GPUSampler,
    depth: *mut SDL_GPUTexture,
    depth_size: (u32, u32),
    /// Outdoor shadow coverage, half the framebuffer; recreated with `depth`.
    mask: *mut SDL_GPUTexture,
    mask_size: (u32, u32),
    /// Persistent opaque sprites; ranges are owned by `World` blocks.
    sprites: *mut SDL_GPUBuffer,
    sprite_capacity: u32,
    land_ranges: Vec<(u32, u32)>,
    static_ranges: Vec<(u32, u32)>,
    /// Elevated interior floors (stencil=4 receivers for indoor leans).
    floor_ranges: Vec<(u32, u32)>,
    /// Opaque roofs (FLAG_ROOF); stencil=2.
    roof_ranges: Vec<(u32, u32)>,
    /// Trees/foliage after grass blades (depth-off meadow must not cover canopies).
    foliage_ranges: Vec<(u32, u32)>,
    mobile: List,
    translucent: List,
    overlay: List,
    /// Foot ovals under walkers — separate from house/tree casters so we don't re-upload ~1k
    /// static shadows every frame when only mobiles move.
    mobile_shadows: List,
    /// Shadow proxies of buildings, decks and trees, drawn into `mask`.
    shadow_casters: List,
    /// Deck / column pads on water: drawn with a stencil that ignores wall bit 0x80
    /// so pillar art cannot erase the foot pad under a bridge column.
    shadow_water: List,
    /// Column foot pads (stencil off).
    shadow_columns: List,
    /// Unused mark list (roofs/floors marked from ranges).
    roof_marks: List,
    clear: SDL_FColor,
    /// SDL GPU driver name (`metal` on macOS).
    pub driver: String,
}

/// A growable storage buffer rewritten whole when its contents change.
struct List {
    buffer: *mut SDL_GPUBuffer,
    capacity: u32,
    count: u32,
}

impl List {
    const EMPTY: List = List { buffer: null_mut(), capacity: 0, count: 0 };
}

impl Renderer {
    pub fn new(window: *mut SDL_Window, atlas_layers: u32, sprite_capacity: u32, hues: &Hues) -> Result<Self> {
        unsafe {
            let device = create_metal_device()?;
            if !SDL_ClaimWindowForGPUDevice(device, window) {
                bail!(sdl_error());
            }
            let present = if SDL_WindowSupportsGPUPresentMode(device, window, SDL_GPU_PRESENTMODE_MAILBOX) {
                SDL_GPU_PRESENTMODE_MAILBOX
            } else {
                SDL_GPU_PRESENTMODE_VSYNC
            };
            SDL_SetGPUSwapchainParameters(device, window, SDL_GPU_SWAPCHAINCOMPOSITION_SDR, present);
            let driver = gpu_driver_name(device);

            let mut r = Self {
                device,
                window,
                pipeline: null_mut(),
                mobile_pipeline: null_mut(),
                translucent_pipeline: null_mut(),
                overlay_pipeline: null_mut(),
                shadow_pipeline: null_mut(),
                shadow_foot_floor_pipeline: null_mut(),
                grass_mark_pipeline: null_mut(),
                grass_blade_pipeline: null_mut(),
                roof_mark_pipeline: null_mut(),
                wall_mark_pipeline: null_mut(),
                shadow_mask_pipeline: null_mut(),
                water_mark_pipeline: null_mut(),
                shadow_apply_pipeline: null_mut(),
                shadow_water_pipeline: null_mut(),
                shadow_column_pipeline: null_mut(),
                depth_format: SDL_GPU_TEXTUREFORMAT_INVALID,
                atlas: null_mut(),
                relief: null_mut(),
                hues: null_mut(),
                sampler: null_mut(),
                linear_sampler: null_mut(),
                depth: null_mut(),
                depth_size: (0, 0),
                mask: null_mut(),
                mask_size: (0, 0),
                sprites: null_mut(),
                sprite_capacity,
                land_ranges: Vec::new(),
                static_ranges: Vec::new(),
                floor_ranges: Vec::new(),
                roof_ranges: Vec::new(),
                foliage_ranges: Vec::new(),
                mobile: List::EMPTY,
                translucent: List::EMPTY,
                overlay: List::EMPTY,
                mobile_shadows: List::EMPTY,
                shadow_casters: List::EMPTY,
                shadow_water: List::EMPTY,
                shadow_columns: List::EMPTY,
                roof_marks: List::EMPTY,
                clear: SDL_FColor { r: 0.02, g: 0.02, b: 0.03, a: 1.0 },
                driver,
            };
            r.sprites = r.create_storage(sprite_capacity)?;
            r.depth_format = [SDL_GPU_TEXTUREFORMAT_D32_FLOAT_S8_UINT, SDL_GPU_TEXTUREFORMAT_D24_UNORM_S8_UINT]
                .into_iter()
                .find(|&f| {
                    SDL_GPUTextureSupportsFormat(device, f, SDL_GPU_TEXTURETYPE_2D, SDL_GPU_TEXTUREUSAGE_DEPTH_STENCIL_TARGET)
                })
                .ok_or_else(|| anyhow!("no depth-stencil format"))?;
            [
                r.pipeline,
                r.mobile_pipeline,
                r.translucent_pipeline,
                r.overlay_pipeline,
                r.shadow_pipeline,
                r.shadow_foot_floor_pipeline,
                r.grass_mark_pipeline,
                r.water_mark_pipeline,
                r.grass_blade_pipeline,
                r.roof_mark_pipeline,
                r.shadow_apply_pipeline,
                r.wall_mark_pipeline,
                r.shadow_water_pipeline,
                r.shadow_column_pipeline,
            ] = r.create_pipelines()?;
            let atlas_info = SDL_GPUTextureCreateInfo {
                r#type: SDL_GPU_TEXTURETYPE_2D_ARRAY,
                format: SDL_GPU_TEXTUREFORMAT_R8G8B8A8_UNORM,
                usage: SDL_GPU_TEXTUREUSAGE_SAMPLER,
                width: PAGE,
                height: PAGE,
                layer_count_or_depth: atlas_layers,
                num_levels: 1,
                sample_count: SDL_GPU_SAMPLECOUNT_1,
                props: SDL_PropertiesID(0),
            };
            r.atlas = check(SDL_CreateGPUTexture(device, &atlas_info))?;
            r.relief = check(SDL_CreateGPUTexture(device, &atlas_info))?;
            // Point sampling — classic UO crisp pixels. Do NOT clamp max_lod to 0: that can
            // black-out 2D-array atlas samples on Metal and ruin procedural grass Voronoi mixes.
            r.sampler = check(SDL_CreateGPUSampler(
                device,
                &SDL_GPUSamplerCreateInfo {
                    min_filter: SDL_GPU_FILTER_NEAREST,
                    mag_filter: SDL_GPU_FILTER_NEAREST,
                    mipmap_mode: SDL_GPU_SAMPLERMIPMAPMODE_NEAREST,
                    address_mode_u: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_v: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_w: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    ..Default::default()
                },
            ))?;
            r.linear_sampler = check(SDL_CreateGPUSampler(
                device,
                &SDL_GPUSamplerCreateInfo {
                    min_filter: SDL_GPU_FILTER_LINEAR,
                    mag_filter: SDL_GPU_FILTER_LINEAR,
                    mipmap_mode: SDL_GPU_SAMPLERMIPMAPMODE_NEAREST,
                    address_mode_u: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_v: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_w: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    ..Default::default()
                },
            ))?;
            r.upload_hues(hues)?;
            Ok(r)
        }
    }

    /// Opaque / mobile / translucent / overlay / early shadow / grass mark+blades /
    /// roof mark + shadow mask / apply pipelines.
    unsafe fn create_pipelines(&self) -> Result<[*mut SDL_GPUGraphicsPipeline; 14]> {
        let vertex_slots = || vec![shader::buffer(1, 0, 0), shader::buffer(0, 0, 1)];
        // World FS reads sprites[] for seams. Mobile FS needs no storage — UV/layer come in VsOut.
        let fragment_slots = || {
            vec![
                shader::buffer(1, 0, 0),
                shader::buffer(0, 0, 1),
                shader::texture(2, 0, 0),
                shader::texture(2, 1, 1),
                shader::texture(2, 3, 2),
                shader::sampler(2, 2, 0),
            ]
        };
        let mobile_fs_slots = || {
            vec![
                shader::buffer(1, 0, 0),
                shader::texture(2, 0, 0),
                shader::texture(2, 1, 1),
                shader::sampler(2, 2, 0),
            ]
        };
        // Alpha mark only needs atlas (+ sprites for vs layer_iid via storage on vs).
        let alpha_mark_fs_slots = || {
            vec![
                shader::texture(2, 0, 0),
                shader::sampler(2, 2, 0),
            ]
        };
        let msl = wgsl_to_msl(
            "sprite.wgsl",
            SPRITE_WGSL,
            vec![
                ("vs_main", vertex_slots()),
                ("fs_main", fragment_slots()),
                ("fs_grass_mark", fragment_slots()),
                ("fs_water_mark", fragment_slots()),
                ("fs_grass_blades", fragment_slots()),
                ("fs_alpha_mark", alpha_mark_fs_slots()),
                ("vs_mobile", vertex_slots()),
                ("fs_mobile", mobile_fs_slots()),
                ("vs_shadow", vertex_slots()),
                ("fs_shadow", vec![shader::buffer(1, 0, 0)]),
                ("fs_shadow_mask", vec![]),
                ("vs_screen", vec![]),
                (
                    "fs_shadow_apply",
                    vec![shader::buffer(1, 0, 0), shader::texture(2, 4, 0), shader::sampler(2, 5, 0)],
                ),
            ],
        )?;
        let code = CString::new(msl.source)?;
        let make = |stage, entry: &str, samplers, storage, uniforms| -> Result<*mut SDL_GPUShader> {
            let name = CString::new(msl.entries[entry].as_str())?;
            unsafe {
                check(SDL_CreateGPUShader(
                    self.device,
                    &SDL_GPUShaderCreateInfo {
                        code_size: code.as_bytes().len(),
                        code: code.as_ptr() as *const u8,
                        entrypoint: name.as_ptr(),
                        format: SDL_GPU_SHADERFORMAT_MSL,
                        stage,
                        num_samplers: samplers,
                        num_storage_textures: 0,
                        num_storage_buffers: storage,
                        num_uniform_buffers: uniforms,
                        props: SDL_PropertiesID(0),
                    },
                ))
            }
        };
        let vs = make(SDL_GPU_SHADERSTAGE_VERTEX, "vs_main", 0, 1, 1)?;
        let fs = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_main", 3, 1, 1)?;
        let fs_grass_mark = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_grass_mark", 3, 1, 1)?;
        let fs_water_mark = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_water_mark", 3, 1, 1)?;
        let fs_grass_blades = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_grass_blades", 3, 1, 1)?;
        let fs_alpha_mark = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_alpha_mark", 1, 0, 0)?;
        let vs_mobile = make(SDL_GPU_SHADERSTAGE_VERTEX, "vs_mobile", 0, 1, 1)?;
        // atlas + hues samplers, no storage buffer, cam uniform
        let fs_mobile = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_mobile", 2, 0, 1)?;
        let vs_shadow = make(SDL_GPU_SHADERSTAGE_VERTEX, "vs_shadow", 0, 1, 1)?;
        let fs_shadow = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_shadow", 0, 0, 1)?;
        let fs_shadow_mask = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_shadow_mask", 0, 0, 0)?;
        let vs_screen = make(SDL_GPU_SHADERSTAGE_VERTEX, "vs_screen", 0, 0, 0)?;
        let fs_shadow_apply = make(SDL_GPU_SHADERSTAGE_FRAGMENT, "fs_shadow_apply", 1, 0, 1)?;

        let swap_fmt = unsafe { SDL_GetGPUSwapchainTextureFormat(self.device, self.window) };
        let alpha_blend = SDL_GPUColorTargetBlendState {
            src_color_blendfactor: SDL_GPU_BLENDFACTOR_SRC_ALPHA,
            dst_color_blendfactor: SDL_GPU_BLENDFACTOR_ONE_MINUS_SRC_ALPHA,
            color_blend_op: SDL_GPU_BLENDOP_ADD,
            src_alpha_blendfactor: SDL_GPU_BLENDFACTOR_ONE,
            dst_alpha_blendfactor: SDL_GPU_BLENDFACTOR_ONE_MINUS_SRC_ALPHA,
            alpha_blend_op: SDL_GPU_BLENDOP_ADD,
            enable_blend: true,
            ..Default::default()
        };
        let shadow_blend = alpha_blend;
        // Stencil mark: no color; depth-tested so only the visible land surface is tagged.
        let mark_blend = SDL_GPUColorTargetBlendState {
            enable_blend: false,
            enable_color_write_mask: true,
            color_write_mask: SDL_GPUColorComponentFlags(0),
            ..Default::default()
        };
        let pipeline = |vs, fs, depth: SDL_GPUDepthStencilState, blend: SDL_GPUColorTargetBlendState| {
            let color = SDL_GPUColorTargetDescription {
                format: swap_fmt,
                blend_state: blend,
            };
            let info = SDL_GPUGraphicsPipelineCreateInfo {
                vertex_shader: vs,
                fragment_shader: fs,
                primitive_type: SDL_GPU_PRIMITIVETYPE_TRIANGLESTRIP,
                rasterizer_state: SDL_GPURasterizerState {
                    fill_mode: SDL_GPU_FILLMODE_FILL,
                    cull_mode: SDL_GPU_CULLMODE_NONE,
                    ..Default::default()
                },
                depth_stencil_state: depth,
                target_info: SDL_GPUGraphicsPipelineTargetInfo {
                    color_target_descriptions: &color,
                    num_color_targets: 1,
                    depth_stencil_format: self.depth_format,
                    has_depth_stencil_target: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            check(unsafe { SDL_CreateGPUGraphicsPipeline(self.device, &info) })
        };
        // Coverage into the shadow mask: no depth-stencil target, MAX so casters only ever union.
        let mask_pipeline = |vs, fs| {
            let color = SDL_GPUColorTargetDescription {
                format: MASK_FORMAT,
                blend_state: SDL_GPUColorTargetBlendState {
                    src_color_blendfactor: SDL_GPU_BLENDFACTOR_ONE,
                    dst_color_blendfactor: SDL_GPU_BLENDFACTOR_ONE,
                    color_blend_op: SDL_GPU_BLENDOP_MAX,
                    src_alpha_blendfactor: SDL_GPU_BLENDFACTOR_ONE,
                    dst_alpha_blendfactor: SDL_GPU_BLENDFACTOR_ONE,
                    alpha_blend_op: SDL_GPU_BLENDOP_MAX,
                    enable_blend: true,
                    ..Default::default()
                },
            };
            let info = SDL_GPUGraphicsPipelineCreateInfo {
                vertex_shader: vs,
                fragment_shader: fs,
                primitive_type: SDL_GPU_PRIMITIVETYPE_TRIANGLESTRIP,
                rasterizer_state: SDL_GPURasterizerState {
                    fill_mode: SDL_GPU_FILLMODE_FILL,
                    cull_mode: SDL_GPU_CULLMODE_NONE,
                    ..Default::default()
                },
                target_info: SDL_GPUGraphicsPipelineTargetInfo {
                    color_target_descriptions: &color,
                    num_color_targets: 1,
                    has_depth_stencil_target: false,
                    ..Default::default()
                },
                ..Default::default()
            };
            check(unsafe { SDL_CreateGPUGraphicsPipeline(self.device, &info) })
        };
        // Explicit field init — `..Default` left stencil masks/ops at 0/INVALID and the
        // `depth(write)` helper's name made it easy to confuse write with enable_depth_test.
        // Life/NPC pass must test+write like opaque world geometry.
        let depth_on = |write: bool| SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_LESS_OR_EQUAL,
            back_stencil_state: SDL_GPUStencilOpState {
                fail_op: SDL_GPU_STENCILOP_KEEP,
                pass_op: SDL_GPU_STENCILOP_KEEP,
                depth_fail_op: SDL_GPU_STENCILOP_KEEP,
                compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            },
            front_stencil_state: SDL_GPUStencilOpState {
                fail_op: SDL_GPU_STENCILOP_KEEP,
                pass_op: SDL_GPU_STENCILOP_KEEP,
                depth_fail_op: SDL_GPU_STENCILOP_KEEP,
                compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            },
            compare_mask: 0xFF,
            write_mask: 0xFF,
            enable_depth_test: true,
            enable_depth_write: write,
            enable_stencil_test: false,
            ..Default::default()
        };
        // Outdoor foot ovals: same reject mask as land proxies — never roof/wall/floor/water.
        // Floors get a separate pass (stencil == 4) so indoor/pier walkers keep a pad.
        let stencil_ground_only = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_KEEP,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_EQUAL,
        };
        let shadow_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: stencil_ground_only,
            front_stencil_state: stencil_ground_only,
            // floor|roof|wall|water|once — yard(0)/meadow(1) only.
            compare_mask: 0xD6,
            write_mask: 0x00,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        let stencil_on_floor = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_KEEP,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_EQUAL,
        };
        let shadow_foot_floor_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: stencil_on_floor,
            front_stencil_state: stencil_on_floor,
            compare_mask: 0x04,
            write_mask: 0x00,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        let overlay_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: SDL_GPUStencilOpState {
                fail_op: SDL_GPU_STENCILOP_KEEP,
                pass_op: SDL_GPU_STENCILOP_KEEP,
                depth_fail_op: SDL_GPU_STENCILOP_KEEP,
                compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            },
            front_stencil_state: SDL_GPUStencilOpState {
                fail_op: SDL_GPU_STENCILOP_KEEP,
                pass_op: SDL_GPU_STENCILOP_KEEP,
                depth_fail_op: SDL_GPU_STENCILOP_KEEP,
                compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            },
            compare_mask: 0xFF,
            write_mask: 0x00,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: false,
            ..Default::default()
        };
        let stencil_replace = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_REPLACE,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
        };
        let stencil_equal = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_KEEP,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_EQUAL,
        };
        let grass_mark_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_LESS_OR_EQUAL,
            enable_depth_test: true,
            enable_depth_write: false,
            enable_stencil_test: true,
            compare_mask: 0xFF,
            write_mask: 0xFF,
            front_stencil_state: stencil_replace,
            back_stencil_state: stencil_replace,
            ..Default::default()
        };
        let grass_blade_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            // Low bits only: 0x80 (wall) rides on top of the meadow mark.
            compare_mask: 0x3F,
            write_mask: 0x00,
            front_stencil_state: stencil_equal,
            back_stencil_state: stencil_equal,
            ..Default::default()
        };
        // Roof receivers: depth-tested mark (visible roof texels only → stencil=2). Fully explicit
        // so Metal does not inherit INVALID stencil ops from `..Default`.
        let roof_mark_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_LESS_OR_EQUAL,
            back_stencil_state: stencil_replace,
            front_stencil_state: stencil_replace,
            compare_mask: 0xFF,
            write_mask: 0xFF,
            enable_depth_test: true,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        // Walls, trunks, rocks: bit 0x80 on their visible texels (the low bits stay as they were).
        let wall_mark_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_LESS_OR_EQUAL,
            back_stencil_state: stencil_replace,
            front_stencil_state: stencil_replace,
            compare_mask: 0xFF,
            write_mask: 0x80,
            enable_depth_test: true,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        // Outdoor proxies: plain ground only (0 yard/water, 1 meadow). Roofs (2), floors (3),
        // walls (0x80) skipped. Each ground pixel is shaded once: pass INVERTs bit 0x40 so
        // overlapping wall cells cannot pile into a black square.
        // Test is `reference OP stored`: 2 > stored (and after the first hit, 2 > 0x40 fails).
        // Yard(0)/meadow(1) only. No wall/roof/once/water/pier-floor — land diamonds
        // were stamping square pads on pier boards and the sea.
        let stencil_ground_once = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_INVERT,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_EQUAL,
        };
        let shadow_apply_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: stencil_ground_once,
            front_stencil_state: stencil_ground_once,
            // wall|roof|once|water|floor — yard/meadow only. Pier boards (4) stay clean;
            // water gets early soft column pads; mobiles still use the not-wall pipe.
            compare_mask: 0xD6,
            write_mask: 0x40,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };

        // Visible water texels: set bit 0x10 (preserves meadow/yard low bits).
        let water_mark_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_LESS_OR_EQUAL,
            back_stencil_state: stencil_replace,
            front_stencil_state: stencil_replace,
            compare_mask: 0xFF,
            write_mask: 0x10,
            enable_depth_test: true,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        let stencil_on_water = SDL_GPUStencilOpState {
            fail_op: SDL_GPU_STENCILOP_KEEP,
            pass_op: SDL_GPU_STENCILOP_KEEP,
            depth_fail_op: SDL_GPU_STENCILOP_KEEP,
            compare_op: SDL_GPU_COMPAREOP_EQUAL,
        };
        // Water mark bit only — pads on open water, never on wall-marked post texels.
        let shadow_water_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: stencil_on_water,
            front_stencil_state: stencil_on_water,
            compare_mask: 0x10,
            write_mask: 0x00,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        // Column feet: water mark only (drawn before floors so boards cannot carve the pad
        // into diamond segments). Same receiver as deck pads.
        let shadow_column_depth = SDL_GPUDepthStencilState {
            compare_op: SDL_GPU_COMPAREOP_ALWAYS,
            back_stencil_state: stencil_on_water,
            front_stencil_state: stencil_on_water,
            compare_mask: 0x10,
            write_mask: 0x00,
            enable_depth_test: false,
            enable_depth_write: false,
            enable_stencil_test: true,
            ..Default::default()
        };
        let result = (|| {
            Ok([
                pipeline(vs, fs, depth_on(true), alpha_blend)?,
                // Life/NPC: same depth test+write as world (not overlay / not write-only helper).
                pipeline(vs_mobile, fs_mobile, depth_on(true), alpha_blend)?,
                // Rain/snow/leaves sorted back-to-front — depth test culls streaks against iso
                // roofs that already cover those screen pixels (looked like "no weather").
                pipeline(vs, fs, overlay_depth, alpha_blend)?,
                pipeline(vs, fs, overlay_depth, alpha_blend)?,
                pipeline(vs_shadow, fs_shadow, shadow_depth, shadow_blend)?,
                pipeline(vs_shadow, fs_shadow, shadow_foot_floor_depth, shadow_blend)?,
                pipeline(vs, fs_grass_mark, grass_mark_depth, mark_blend)?,
                pipeline(vs, fs_water_mark, water_mark_depth, mark_blend)?,
                pipeline(vs, fs_grass_blades, grass_blade_depth, alpha_blend)?,
                pipeline(vs, fs_alpha_mark, roof_mark_depth, mark_blend)?,
                // Outdoor proxies: soft coverage onto plain ground only (stencil 0/1).
                pipeline(vs_shadow, fs_shadow, shadow_apply_depth, shadow_blend)?,
                pipeline(vs, fs_alpha_mark, wall_mark_depth, mark_blend)?,
                // Water deck / column pads: ignore wall stencil bit.
                pipeline(vs_shadow, fs_shadow, shadow_water_depth, shadow_blend)?,
                pipeline(vs_shadow, fs_shadow, shadow_column_depth, shadow_blend)?,
            ])
        })();
        unsafe {
            for s in [
                vs,
                fs,
                fs_grass_mark,
                fs_water_mark,
                fs_grass_blades,
                fs_alpha_mark,
                vs_mobile,
                fs_mobile,
                vs_shadow,
                fs_shadow,
                fs_shadow_mask,
                vs_screen,
                fs_shadow_apply,
            ] {
                SDL_ReleaseGPUShader(self.device, s);
            }
        }
        result
    }

    /// Copies `bytes` into a fresh upload transfer buffer; caller releases it after the copy pass.
    unsafe fn staging(&self, bytes: &[&[u8]]) -> Result<*mut SDL_GPUTransferBuffer> {
        let size: usize = bytes.iter().map(|b| b.len()).sum();
        unsafe {
            let tb = check(SDL_CreateGPUTransferBuffer(
                self.device,
                &SDL_GPUTransferBufferCreateInfo {
                    usage: SDL_GPU_TRANSFERBUFFERUSAGE_UPLOAD,
                    size: size as u32,
                    props: SDL_PropertiesID(0),
                },
            ))?;
            let dst = SDL_MapGPUTransferBuffer(self.device, tb, false) as *mut u8;
            if dst.is_null() {
                SDL_ReleaseGPUTransferBuffer(self.device, tb);
                bail!(sdl_error());
            }
            let mut off = 0;
            for b in bytes {
                std::ptr::copy_nonoverlapping(b.as_ptr(), dst.add(off), b.len());
                off += b.len();
            }
            SDL_UnmapGPUTransferBuffer(self.device, tb);
            Ok(tb)
        }
    }

    unsafe fn upload_texture_regions(&self, uploads: &[(SDL_GPUTextureRegion, &[u8])]) -> Result<()> {
        if uploads.is_empty() {
            return Ok(());
        }
        unsafe {
            let tb = self.staging(&uploads.iter().map(|u| u.1).collect::<Vec<_>>())?;
            let cmd = check(SDL_AcquireGPUCommandBuffer(self.device))?;
            let pass = SDL_BeginGPUCopyPass(cmd);
            let mut off = 0u32;
            for (region, bytes) in uploads {
                let src = SDL_GPUTextureTransferInfo {
                    transfer_buffer: tb,
                    offset: off,
                    pixels_per_row: region.w,
                    rows_per_layer: region.h,
                };
                SDL_UploadToGPUTexture(pass, &src, region, false);
                off += bytes.len() as u32;
            }
            SDL_EndGPUCopyPass(pass);
            let ok = SDL_SubmitGPUCommandBuffer(cmd);
            SDL_ReleaseGPUTransferBuffer(self.device, tb);
            if !ok {
                bail!(sdl_error());
            }
            Ok(())
        }
    }

    fn upload_hues(&mut self, hues: &Hues) -> Result<()> {
        let rows = hues.ramps.len().max(1) as u32;
        let mut px = Vec::with_capacity(rows as usize * 32 * 4);
        for ramp in &hues.ramps {
            for &c in ramp {
                px.extend_from_slice(&uo_assets::color::rgba(c));
            }
        }
        if px.is_empty() {
            px.resize(32 * 4, 0);
        }
        unsafe {
            self.hues = check(SDL_CreateGPUTexture(
                self.device,
                &SDL_GPUTextureCreateInfo {
                    r#type: SDL_GPU_TEXTURETYPE_2D,
                    format: SDL_GPU_TEXTUREFORMAT_R8G8B8A8_UNORM,
                    usage: SDL_GPU_TEXTUREUSAGE_SAMPLER,
                    width: 32,
                    height: rows,
                    layer_count_or_depth: 1,
                    num_levels: 1,
                    sample_count: SDL_GPU_SAMPLECOUNT_1,
                    props: SDL_PropertiesID(0),
                },
            ))?;
            let region = SDL_GPUTextureRegion { texture: self.hues, w: 32, h: rows, d: 1, ..Default::default() };
            self.upload_texture_regions(&[(region, &px)])
        }
    }

    pub fn upload_atlas(&mut self, uploads: &[Upload]) -> Result<()> {
        let region = |texture, u: &Upload| SDL_GPUTextureRegion {
            texture,
            layer: u.rect.layer,
            x: u.rect.x,
            y: u.rect.y,
            w: u.rect.w,
            h: u.rect.h,
            d: 1,
            ..Default::default()
        };
        let mut regions: Vec<_> = uploads.iter().map(|u| (region(self.atlas, u), u.pixels.as_slice())).collect();
        regions.extend(uploads.iter().filter_map(|u| Some((region(self.relief, u), u.relief.as_deref()?))));
        // Keep each transfer buffer moderate; a full atlas refill is hundreds of MB.
        for chunk in regions.chunks(4096) {
            unsafe { self.upload_texture_regions(chunk)? };
        }
        Ok(())
    }

    unsafe fn create_storage(&self, sprites: u32) -> Result<*mut SDL_GPUBuffer> {
        unsafe {
            check(SDL_CreateGPUBuffer(
                self.device,
                &SDL_GPUBufferCreateInfo {
                    usage: SDL_GPU_BUFFERUSAGE_GRAPHICS_STORAGE_READ,
                    size: sprites * size_of::<GpuSprite>() as u32,
                    props: SDL_PropertiesID(0),
                },
            ))
        }
    }

    /// Writes `(sprite offset, sprites)` regions in one copy pass. Copies run in submission order,
    /// so frames already in flight keep reading the old contents of untouched ranges.
    unsafe fn write_buffer(
        &self,
        buffer: *mut SDL_GPUBuffer,
        regions: &[(u32, &[GpuSprite])],
        cycle: bool,
    ) -> Result<()> {
        let regions: Vec<(u32, &[u8])> =
            regions.iter().filter(|r| !r.1.is_empty()).map(|(o, s)| (*o, bytemuck::cast_slice(*s))).collect();
        if regions.is_empty() {
            return Ok(());
        }
        unsafe {
            let tb = self.staging(&regions.iter().map(|r| r.1).collect::<Vec<_>>())?;
            let cmd = check(SDL_AcquireGPUCommandBuffer(self.device))?;
            let pass = SDL_BeginGPUCopyPass(cmd);
            let mut src = 0u32;
            for (off, bytes) in &regions {
                SDL_UploadToGPUBuffer(
                    pass,
                    &SDL_GPUTransferBufferLocation { transfer_buffer: tb, offset: src },
                    &SDL_GPUBufferRegion {
                        buffer,
                        offset: off * size_of::<GpuSprite>() as u32,
                        size: bytes.len() as u32,
                    },
                    cycle,
                );
                src += bytes.len() as u32;
            }
            SDL_EndGPUCopyPass(pass);
            let ok = SDL_SubmitGPUCommandBuffer(cmd);
            SDL_ReleaseGPUTransferBuffer(self.device, tb);
            if !ok {
                bail!(sdl_error());
            }
        }
        Ok(())
    }

    pub fn sprite_capacity(&self) -> u32 {
        self.sprite_capacity
    }

    /// Writes opaque sprites into the persistent sprite buffer at the given offsets.
    pub fn write_sprites(&mut self, regions: &[(u32, Vec<GpuSprite>)]) -> Result<()> {
        let regions: Vec<(u32, &[GpuSprite])> = regions.iter().map(|(o, s)| (*o, s.as_slice())).collect();
        unsafe { self.write_buffer(self.sprites, &regions, false) }
    }

    unsafe fn set_list(&self, list: &mut List, sprites: &[GpuSprite]) -> Result<()> {
        unsafe {
            if sprites.len() as u32 > list.capacity {
                if !list.buffer.is_null() {
                    SDL_ReleaseGPUBuffer(self.device, list.buffer);
                }
                let cap = (sprites.len() as u32).next_power_of_two().max(1024);
                list.buffer = self.create_storage(cap)?;
                list.capacity = cap;
            }
            list.count = sprites.len() as u32;
            self.write_buffer(list.buffer, &[(0, sprites)], true)
        }
    }

    /// Screen overlay (title/sliders). Depth test off; drawn last.
    pub fn set_overlay(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut list = std::mem::replace(&mut self.overlay, List::EMPTY);
        let r = unsafe { self.set_list(&mut list, sprites) };
        self.overlay = list;
        r
    }

    /// Replaces the translucent list, drawn back to front after everything opaque.
    pub fn set_clear(&mut self, rgb: [f32; 3]) {
        self.clear = SDL_FColor { r: rgb[0], g: rgb[1], b: rgb[2], a: 1.0 };
    }

    /// Walkers and riders on top of map statics, still depth-tested/written.
    pub fn set_mobiles(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut list = std::mem::replace(&mut self.mobile, List::EMPTY);
        let r = unsafe { self.set_list(&mut list, sprites) };
        self.mobile = list;
        r
    }

    pub fn set_translucent(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut list = std::mem::replace(&mut self.translucent, List::EMPTY);
        let r = unsafe { self.set_list(&mut list, sprites) };
        self.translucent = list;
        r
    }

    /// Soft ovals under mobiles only — upload is tiny; keep house/tree shadows in `set_shadow_casters`.
    pub fn set_mobile_shadows(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut list = std::mem::replace(&mut self.mobile_shadows, List::EMPTY);
        let r = unsafe { self.set_list(&mut list, sprites) };
        self.mobile_shadows = list;
        r
    }

    /// Building / tree proxies → `shadow_casters`; deck pads → `shadow_water`;
    /// pillar feet (uv.x<0, uv.y≥0.5) → `shadow_columns`.
    pub fn set_shadow_casters(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut land = Vec::new();
        let mut decks = Vec::new();
        let mut columns = Vec::new();
        for s in sprites.iter().copied() {
            if s.uv[1] >= 0.5 {
                if s.uv[0] < 0.0 {
                    columns.push(s);
                } else {
                    decks.push(s);
                }
            } else {
                land.push(s);
            }
        }
        let mut land_list = std::mem::replace(&mut self.shadow_casters, List::EMPTY);
        let mut deck_list = std::mem::replace(&mut self.shadow_water, List::EMPTY);
        let mut col_list = std::mem::replace(&mut self.shadow_columns, List::EMPTY);
        unsafe {
            self.set_list(&mut land_list, &land)?;
            self.set_list(&mut deck_list, &decks)?;
            self.set_list(&mut col_list, &columns)?;
        }
        self.shadow_casters = land_list;
        self.shadow_water = deck_list;
        self.shadow_columns = col_list;
        Ok(())
    }

    /// Roof tiles that receive late projection shadows (stencil=2 mark).
    pub fn set_roof_marks(&mut self, sprites: &[GpuSprite]) -> Result<()> {
        let mut list = std::mem::replace(&mut self.roof_marks, List::EMPTY);
        let r = unsafe { self.set_list(&mut list, sprites) };
        self.roof_marks = list;
        r
    }

    /// Ranges of the sprite buffer drawn each frame, as (offset, len): ground first, statics after
    /// the shadows.
    pub fn set_draw_ranges(
        &mut self,
        land: Vec<(u32, u32)>,
        statics: Vec<(u32, u32)>,
        floors: Vec<(u32, u32)>,
        roofs: Vec<(u32, u32)>,
        foliage: Vec<(u32, u32)>,
    ) {
        self.land_ranges = land;
        self.static_ranges = statics;
        self.floor_ranges = floors;
        self.roof_ranges = roofs;
        self.foliage_ranges = foliage;
    }

    unsafe fn ensure_depth(&mut self, w: u32, h: u32) -> Result<()> {
        if self.depth_size == (w, h) && !self.depth.is_null() {
            return Ok(());
        }
        unsafe {
            if !self.depth.is_null() {
                SDL_ReleaseGPUTexture(self.device, self.depth);
            }
            self.depth = check(SDL_CreateGPUTexture(
                self.device,
                &SDL_GPUTextureCreateInfo {
                    r#type: SDL_GPU_TEXTURETYPE_2D,
                    format: self.depth_format,
                    usage: SDL_GPU_TEXTUREUSAGE_DEPTH_STENCIL_TARGET,
                    width: w,
                    height: h,
                    layer_count_or_depth: 1,
                    num_levels: 1,
                    sample_count: SDL_GPU_SAMPLECOUNT_1,
                    props: SDL_PropertiesID(0),
                },
            ))?;
        }
        self.depth_size = (w, h);
        let (mw, mh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
        unsafe {
            if !self.mask.is_null() {
                SDL_ReleaseGPUTexture(self.device, self.mask);
                self.mask = null_mut();
            }
            self.mask = check(SDL_CreateGPUTexture(
                self.device,
                &SDL_GPUTextureCreateInfo {
                    r#type: SDL_GPU_TEXTURETYPE_2D,
                    format: MASK_FORMAT,
                    usage: SDL_GPU_TEXTUREUSAGE_COLOR_TARGET | SDL_GPU_TEXTUREUSAGE_SAMPLER,
                    width: mw,
                    height: mh,
                    layer_count_or_depth: 1,
                    num_levels: 1,
                    sample_count: SDL_GPU_SAMPLECOUNT_1,
                    props: SDL_PropertiesID(0),
                },
            ))?;
        }
        self.mask_size = (mw, mh);
        Ok(())
    }

    /// Renders one frame. `camera` gets its viewport-dependent fields from `fill`, given the
    /// swapchain size in pixels. Returns the swapchain size, or `None` when the window is hidden.
    pub fn frame(&mut self, fill: impl FnOnce(u32, u32) -> CameraUniform) -> Result<Option<(u32, u32)>> {
        unsafe {
            let cmd = check(SDL_AcquireGPUCommandBuffer(self.device))?;
            let mut swap = null_mut();
            let (mut w, mut h) = (0u32, 0u32);
            if !SDL_WaitAndAcquireGPUSwapchainTexture(cmd, self.window, &mut swap, &mut w, &mut h) {
                SDL_CancelGPUCommandBuffer(cmd);
                bail!(sdl_error());
            }
            if swap.is_null() {
                SDL_SubmitGPUCommandBuffer(cmd);
                return Ok(None);
            }
            self.ensure_depth(w, h)?;
            self.draw_world(cmd, swap, &fill(w, h));
            if !SDL_SubmitGPUCommandBuffer(cmd) {
                bail!(sdl_error());
            }
            Ok(Some((w, h)))
        }
    }

    /// Renders one frame into an offscreen target and reads it back as RGBA8.
    pub fn capture(&mut self, w: u32, h: u32, cam: &CameraUniform) -> Result<Vec<u8>> {
        unsafe {
            let format = SDL_GetGPUSwapchainTextureFormat(self.device, self.window);
            let target = check(SDL_CreateGPUTexture(
                self.device,
                &SDL_GPUTextureCreateInfo {
                    r#type: SDL_GPU_TEXTURETYPE_2D,
                    format,
                    usage: SDL_GPU_TEXTUREUSAGE_COLOR_TARGET,
                    width: w,
                    height: h,
                    layer_count_or_depth: 1,
                    num_levels: 1,
                    sample_count: SDL_GPU_SAMPLECOUNT_1,
                    props: SDL_PropertiesID(0),
                },
            ))?;
            let size = w * h * 4;
            let tb = check(SDL_CreateGPUTransferBuffer(
                self.device,
                &SDL_GPUTransferBufferCreateInfo {
                    usage: SDL_GPU_TRANSFERBUFFERUSAGE_DOWNLOAD,
                    size,
                    props: SDL_PropertiesID(0),
                },
            ))?;
            self.ensure_depth(w, h)?;
            let cmd = check(SDL_AcquireGPUCommandBuffer(self.device))?;
            self.draw_world(cmd, target, cam);
            let pass = SDL_BeginGPUCopyPass(cmd);
            let region = SDL_GPUTextureRegion { texture: target, w, h, d: 1, ..Default::default() };
            let dst =
                SDL_GPUTextureTransferInfo { transfer_buffer: tb, offset: 0, pixels_per_row: w, rows_per_layer: h };
            SDL_DownloadFromGPUTexture(pass, &region, &dst);
            SDL_EndGPUCopyPass(pass);
            let fence = SDL_SubmitGPUCommandBufferAndAcquireFence(cmd);
            if fence.is_null() {
                bail!(sdl_error());
            }
            SDL_WaitForGPUFences(self.device, true, &fence, 1);
            SDL_ReleaseGPUFence(self.device, fence);
            let src = SDL_MapGPUTransferBuffer(self.device, tb, false) as *const u8;
            let mut px = std::slice::from_raw_parts(src, size as usize).to_vec();
            SDL_UnmapGPUTransferBuffer(self.device, tb);
            SDL_ReleaseGPUTransferBuffer(self.device, tb);
            SDL_ReleaseGPUTexture(self.device, target);
            if format == SDL_GPU_TEXTUREFORMAT_B8G8R8A8_UNORM || format == SDL_GPU_TEXTUREFORMAT_B8G8R8A8_UNORM_SRGB {
                for p in px.chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
            }
            Ok(px)
        }
    }

    unsafe fn draw_world(&self, cmd: *mut SDL_GPUCommandBuffer, target: *mut SDL_GPUTexture, cam: &CameraUniform) {
        unsafe {
            let color = SDL_GPUColorTargetInfo {
                texture: target,
                clear_color: self.clear,
                load_op: SDL_GPU_LOADOP_CLEAR,
                store_op: SDL_GPU_STOREOP_STORE,
                ..Default::default()
            };
            let depth = SDL_GPUDepthStencilTargetInfo {
                texture: self.depth,
                clear_depth: 1.0,
                load_op: SDL_GPU_LOADOP_CLEAR,
                store_op: SDL_GPU_STOREOP_DONT_CARE,
                stencil_load_op: SDL_GPU_LOADOP_CLEAR,
                stencil_store_op: SDL_GPU_STOREOP_DONT_CARE,
                cycle: true,
                ..Default::default()
            };
            let pass = SDL_BeginGPURenderPass(cmd, &color, 1, &depth);
            let samplers = [
                SDL_GPUTextureSamplerBinding { texture: self.atlas, sampler: self.sampler },
                SDL_GPUTextureSamplerBinding { texture: self.hues, sampler: self.sampler },
                SDL_GPUTextureSamplerBinding { texture: self.relief, sampler: self.sampler },
            ];
            SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
            SDL_PushGPUVertexUniformData(cmd, 0, cam as *const CameraUniform as *const _, size_of::<CameraUniform>() as u32);
            SDL_PushGPUFragmentUniformData(cmd, 0, cam as *const CameraUniform as *const _, size_of::<CameraUniform>() as u32);
            SDL_SetGPUStencilReference(pass, 0);

            SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
            SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
            SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
            for &(off, len) in &self.land_ranges {
                SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
            }
            // Stamp stencil=1 on visible meadow (depth-tested). Water/roads that won depth stay 0.
            if !self.land_ranges.is_empty() {
                SDL_SetGPUStencilReference(pass, 1);
                SDL_BindGPUGraphicsPipeline(pass, self.grass_mark_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                for &(off, len) in &self.land_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                // Bit 0x10 on visible water — deck/column shadows key off this, never the shore.
                SDL_SetGPUStencilReference(pass, 0x10);
                SDL_BindGPUGraphicsPipeline(pass, self.water_mark_pipeline);
                for &(off, len) in &self.land_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                // Soft column/deck pads NOW — full wet surface, before posts/boards punch
                // floor/wall stencil holes that segment the pads into diamonds.
                if self.shadow_columns.count > 0 {
                    SDL_SetGPUStencilReference(pass, 0x10);
                    SDL_BindGPUGraphicsPipeline(pass, self.shadow_column_pipeline);
                    SDL_BindGPUVertexStorageBuffers(pass, 0, &self.shadow_columns.buffer, 1);
                    SDL_DrawGPUPrimitives(pass, 4, self.shadow_columns.count, 0, 0);
                }
                if self.shadow_water.count > 0 {
                    SDL_SetGPUStencilReference(pass, 0x10);
                    SDL_BindGPUGraphicsPipeline(pass, self.shadow_water_pipeline);
                    SDL_BindGPUVertexStorageBuffers(pass, 0, &self.shadow_water.buffer, 1);
                    SDL_DrawGPUPrimitives(pass, 4, self.shadow_water.count, 0, 0);
                }
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                SDL_SetGPUStencilReference(pass, 0);
            }
            let draw_shadows = |pass: *mut SDL_GPURenderPass, list: &List| {
                if list.count == 0 {
                    return;
                }
                SDL_BindGPUGraphicsPipeline(pass, self.shadow_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &list.buffer, 1);
                SDL_DrawGPUPrimitives(pass, 4, list.count, 0, 0);
            };
            // Walls (bit 0x80) → floors (mark 3) → roofs (mark 2) → outdoor shadow mask on plain ground.
            for &(off, len) in &self.static_ranges {
                SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
            }
            if !self.static_ranges.is_empty() {
                SDL_SetGPUStencilReference(pass, 0x80);
                SDL_BindGPUGraphicsPipeline(pass, self.wall_mark_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                for &(off, len) in &self.static_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                SDL_SetGPUStencilReference(pass, 0);
            }
            if !self.floor_ranges.is_empty() {
                for &(off, len) in &self.floor_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                // Stencil=4 on every elevated interior floor story. Depth-tested so
                // only visible board texels become the indoor foot-shadow receivers.
                SDL_SetGPUStencilReference(pass, 4);
                SDL_BindGPUGraphicsPipeline(pass, self.roof_mark_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                for &(off, len) in &self.floor_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
            }
            if !self.roof_ranges.is_empty() {
                for &(off, len) in &self.roof_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                SDL_SetGPUStencilReference(pass, 2);
                SDL_BindGPUGraphicsPipeline(pass, self.roof_mark_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                for &(off, len) in &self.roof_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
            }
            // Land proxies after floors/walls/roofs are marked (water pads already early).
            if self.shadow_casters.count > 0 {
                SDL_SetGPUStencilReference(pass, 0);
                SDL_BindGPUGraphicsPipeline(pass, self.shadow_apply_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.shadow_casters.buffer, 1);
                SDL_DrawGPUPrimitives(pass, 4, self.shadow_casters.count, 0, 0);
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
            }
            // Foot ovals after roofs/walls are stencil-marked:
            //   outdoor → yard/meadow only (mask 0xD6);
            //   indoor/pier → elevated floors only (stencil == 4).
            if self.mobile_shadows.count > 0 {
                SDL_SetGPUStencilReference(pass, 0);
                draw_shadows(pass, &self.mobile_shadows);
                SDL_SetGPUStencilReference(pass, 4);
                SDL_BindGPUGraphicsPipeline(pass, self.shadow_foot_floor_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.mobile_shadows.buffer, 1);
                SDL_DrawGPUPrimitives(pass, 4, self.mobile_shadows.count, 0, 0);
                SDL_SetGPUStencilReference(pass, 0);
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
            }
            if self.mobile.count > 0 {
                // Slim mobile pipeline: flat uv_rect+layer (no FS storage). Fat VsOut was sampling
                // empty/wrong atlas texels → coloured-tile flicker, then black legs.
                // Depth test+write via depth_on(true). Do not redraw walls afterward — that, with a
                // far depth bias, rejected every life pixel under overlapping wall quads.
                SDL_BindGPUGraphicsPipeline(pass, self.mobile_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.mobile.buffer, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                SDL_DrawGPUPrimitives(pass, 4, self.mobile.count, 0, 0);
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
            }
            // Meadow blades over walkers (stencil==1). Depth off — foliage draws *after* this.
            if !self.land_ranges.is_empty() {
                SDL_SetGPUStencilReference(pass, 1);
                SDL_BindGPUGraphicsPipeline(pass, self.grass_blade_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                for &(off, len) in &self.land_ranges {
                    SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
                }
                SDL_BindGPUGraphicsPipeline(pass, self.pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.sprites, 1);
                SDL_BindGPUFragmentSamplers(pass, 0, samplers.as_ptr(), samplers.len() as u32);
                SDL_SetGPUStencilReference(pass, 0);
            }
            for &(off, len) in &self.foliage_ranges {
                SDL_DrawGPUPrimitives(pass, 4, len, 0, off);
            }
            if self.translucent.count > 0 {
                SDL_BindGPUGraphicsPipeline(pass, self.translucent_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.translucent.buffer, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.translucent.buffer, 1);
                SDL_DrawGPUPrimitives(pass, 4, self.translucent.count, 0, 0);
            }
            if self.overlay.count > 0 {
                SDL_BindGPUGraphicsPipeline(pass, self.overlay_pipeline);
                SDL_BindGPUVertexStorageBuffers(pass, 0, &self.overlay.buffer, 1);
                SDL_BindGPUFragmentStorageBuffers(pass, 0, &self.overlay.buffer, 1);
                SDL_DrawGPUPrimitives(pass, 4, self.overlay.count, 0, 0);
            }
            SDL_EndGPURenderPass(pass);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            SDL_WaitForGPUIdle(self.device);
            for t in [self.atlas, self.relief, self.hues, self.depth, self.mask] {
                if !t.is_null() {
                    SDL_ReleaseGPUTexture(self.device, t);
                }
            }
            for b in [
                self.sprites,
                self.mobile.buffer,
                self.translucent.buffer,
                self.overlay.buffer,
                self.mobile_shadows.buffer,
                self.shadow_casters.buffer,
                self.shadow_water.buffer,
                self.roof_marks.buffer,
            ] {
                if !b.is_null() {
                    SDL_ReleaseGPUBuffer(self.device, b);
                }
            }
            for s in [self.sampler, self.linear_sampler] {
                if !s.is_null() {
                    SDL_ReleaseGPUSampler(self.device, s);
                }
            }
            for p in [
                self.pipeline,
                self.mobile_pipeline,
                self.translucent_pipeline,
                self.overlay_pipeline,
                self.shadow_pipeline,
                self.shadow_foot_floor_pipeline,
                self.grass_mark_pipeline,
                self.water_mark_pipeline,
                self.grass_blade_pipeline,
                self.roof_mark_pipeline,
                self.shadow_mask_pipeline,
                self.shadow_apply_pipeline,
                self.wall_mark_pipeline,
                self.shadow_water_pipeline,
                self.shadow_column_pipeline,
            ] {
                if !p.is_null() {
                    SDL_ReleaseGPUGraphicsPipeline(self.device, p);
                }
            }
            SDL_ReleaseWindowFromGPUDevice(self.device, self.window);
            SDL_DestroyGPUDevice(self.device);
        }
    }
}
