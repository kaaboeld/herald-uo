//! WGSL -> MSL translation, with resource slots laid out the way SDL_GPU's Metal backend binds them:
//! vertex uniforms then storage buffers in [[buffer(n)]], fragment textures and samplers by index.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use naga::back::msl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{ResourceBinding, ShaderStage};

pub struct Msl {
    pub source: String,
    /// WGSL entry point name -> name in the generated MSL.
    pub entries: HashMap<String, String>,
}

pub struct Slot {
    pub group: u32,
    pub binding: u32,
    pub target: msl::BindTarget,
}

pub fn buffer(group: u32, binding: u32, slot: u8) -> Slot {
    Slot { group, binding, target: msl::BindTarget { buffer: Some(slot), ..Default::default() } }
}

pub fn texture(group: u32, binding: u32, slot: u8) -> Slot {
    Slot { group, binding, target: msl::BindTarget { texture: Some(slot), ..Default::default() } }
}

pub fn sampler(group: u32, binding: u32, slot: u8) -> Slot {
    let target = msl::BindTarget { sampler: Some(msl::BindSamplerTarget::Resource(slot)), ..Default::default() };
    Slot { group, binding, target }
}

fn resources(slots: Vec<Slot>) -> msl::EntryPointResources {
    // naga declares a buffer-sizes argument for any runtime-sized array; with unchecked bounds it is
    // never read, so it can sit on a slot SDL_GPU leaves unbound.
    let mut res = msl::EntryPointResources { sizes_buffer: Some(29), ..Default::default() };
    for s in slots {
        res.resources.insert(ResourceBinding { group: s.group, binding: s.binding }, s.target);
    }
    res
}

/// Translates every listed entry point (name, resource slots) of `src` into one MSL source.
pub fn wgsl_to_msl(name: &str, src: &str, entries: Vec<(&str, Vec<Slot>)>) -> Result<Msl> {
    let module = naga::front::wgsl::parse_str(src).map_err(|e| anyhow!("{name}: {}", e.emit_to_string(src)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .map_err(|e| anyhow!("{name}: {}", e.emit_to_string(src)))?;

    // Checked policies need a buffer-sizes binding that SDL_GPU never provides.
    let unchecked = naga::proc::BoundsCheckPolicies {
        index: naga::proc::BoundsCheckPolicy::Unchecked,
        buffer: naga::proc::BoundsCheckPolicy::Unchecked,
        image_load: naga::proc::BoundsCheckPolicy::Unchecked,
        binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
    };
    let mut options = msl::Options {
        lang_version: (2, 4),
        fake_missing_bindings: false,
        bounds_check_policies: unchecked,
        ..Default::default()
    };
    let wanted: Vec<String> = entries.iter().map(|e| e.0.to_string()).collect();
    for (entry, slots) in entries {
        options.per_entry_point_map.insert(entry.to_string(), resources(slots));
    }
    let (source, tr) = msl::write_string(&module, &info, &options, &msl::PipelineOptions::default())
        .with_context(|| format!("{name}: MSL generation"))?;

    let mut names = HashMap::new();
    for want in wanted {
        let i = module
            .entry_points
            .iter()
            .position(|e| e.name == want && matches!(e.stage, ShaderStage::Vertex | ShaderStage::Fragment))
            .ok_or_else(|| anyhow!("{name}: no entry point {want}"))?;
        let msl_name = tr.entry_point_names[i].clone().map_err(|e| anyhow!("{name}: {want}: {e}"))?;
        names.insert(want, msl_name);
    }
    Ok(Msl { source, entries: names })
}
