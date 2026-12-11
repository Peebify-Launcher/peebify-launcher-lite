// ------------ Vulkan Replay ------------
// Replays a recording's Vulkan pipelines on one device made like the game's, through one pipeline cache that starts
// from Unity's cache files and is saved back in Unity's form, so the game finds the pipelines it would compile.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ash::vk;
use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::session::VK_RECORD_OFF_ENV;
use peebify_helpers::shaders::vulkan::{self as records, Template, MAX_FEATURE_WORDS, STATES};
use peebify_helpers::shaders::warm_states::{Reason, Replay};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::warm::note;

const MISSING: Replay = Replay::Unbuildable(Reason::Blob, 0);
const DAMAGED: Replay = Replay::Unbuildable(Reason::Record, 0);
const FEATURES_2: u32 = vk::StructureType::PHYSICAL_DEVICE_FEATURES_2.as_raw() as u32;
const HEADER_BYTES: usize = 16;
const FEATURE_BYTES: usize = HEADER_BYTES + 4 * MAX_FEATURE_WORDS;

// Gives a Vulkan result as the code the states and events carry.
fn code(result: vk::Result) -> u32 {
    result.as_raw() as u32
}

// Makes text Vulkan can read, empty when it holds a nul.
fn c_text(text: &str) -> CString {
    CString::new(text).unwrap_or_default()
}

// ------------ The Device's Features ------------
// Each feature structure is laid out by hand, its type then an empty next pointer then its switches, with room for the
// longest one, so a damaged record can never make the driver write past it.

// Lays out a feature structure of the kind with its switches.
fn feature_block(kind: u32, words: &[u32]) -> Vec<u64> {
    let mut block = vec![0u64; FEATURE_BYTES / 8];
    block[0] = kind as u64;
    for (at, word) in words.iter().take(MAX_FEATURE_WORDS).enumerate() {
        let byte = HEADER_BYTES + 4 * at;
        block[byte / 8] |= u64::from(*word) << (8 * (byte % 8));
    }
    block
}

// Reads a feature structure's switches back, as many as asked.
fn feature_words(block: &[u64], count: usize) -> Vec<u32> {
    (0..count.min(MAX_FEATURE_WORDS))
        .map(|at| {
            let byte = HEADER_BYTES + 4 * at;
            (block[byte / 8] >> (8 * (byte % 8))) as u32
        })
        .collect()
}

// Links the structures through their next pointers and returns the first, or null for none.
fn link(blocks: &mut [Vec<u64>]) -> *mut c_void {
    let mut next = 0u64;
    for block in blocks.iter_mut().rev() {
        block[1] = next;
        next = block.as_ptr() as u64;
    }
    next as *mut c_void
}

// Gives the features the game turned on that this GPU has, each structure with at least one switch on.
unsafe fn features(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    wanted: &[records::Feature],
) -> Vec<Vec<u64>> {
    let mut kinds = vec![FEATURES_2];
    for feature in wanted.iter().filter(|feature| feature.kind != FEATURES_2) {
        kinds.push(feature.kind);
    }
    let mut query: Vec<Vec<u64>> = kinds.iter().map(|kind| feature_block(*kind, &[])).collect();
    let root = link(&mut query);
    (instance.fp_v1_1().get_physical_device_features2)(physical, root.cast());
    let mut blocks = Vec::new();
    let mut dropped = 0;
    for feature in wanted {
        let Some(at) = kinds.iter().position(|kind| *kind == feature.kind) else {
            continue;
        };
        let has = feature_words(&query[at], feature.words.len());
        let on: Vec<u32> = feature.words.iter().zip(&has).map(|(want, has)| want & has).collect();
        dropped += feature.words.iter().zip(&on).filter(|(want, on)| **want != 0 && **on == 0).count();
        if on.iter().any(|word| *word != 0) {
            blocks.push(feature_block(feature.kind, &on));
        }
    }
    if dropped > 0 {
        note(&format!("{dropped} device features the game turned on aren't on this graphics card, so they stay off"));
    }
    blocks
}

// ------------ The Context ------------
// One Vulkan device for the whole run, on the graphics card with the adapter's LUID, with the game's names, extensions
// and features, and the pipeline cache every worker compiles into.
pub struct Context {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    cache: vk::PipelineCache,
    pass2: Option<vk::PFN_vkCreateRenderPass2>,
    driver_version: u32,
    template: Option<Template>,
    lost: AtomicBool,
}

impl Context {
    // Makes the run's device like the one the most items were recorded on, seeding its cache from the files given.
    pub fn for_run(
        luid: u64,
        items: &[Record],
        blobs: &HashMap<Key, &[u8]>,
        seeds: &[PathBuf],
    ) -> Result<Context, String> {
        let mut named: HashMap<Key, usize> = HashMap::new();
        for item in items {
            let device = match item {
                Record::VkGraphics(pipeline) => pipeline.device,
                Record::VkCompute(pipeline) => pipeline.device,
                _ => continue,
            };
            *named.entry(device).or_default() += 1;
        }
        let mut ranked: Vec<(Key, usize)> = named.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let device = ranked
            .iter()
            .find_map(|(key, _)| blobs.get(key).and_then(|bytes| records::Device::decode(bytes)))
            .ok_or("the recording holds no Vulkan device the compile can make")?;
        Context::new(luid, &device, seeds)
    }

    // Starts Vulkan and makes the device on the graphics card with the LUID, as the record describes it.
    fn new(luid: u64, record: &records::Device, seeds: &[PathBuf]) -> Result<Context, String> {
        std::env::set_var(VK_RECORD_OFF_ENV, "1");
        std::env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~");
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("Vulkan isn't installed ({e})"))?;
        let version = unsafe { entry.try_enumerate_instance_version() }.ok().flatten().unwrap_or(vk::API_VERSION_1_0);
        if version < vk::API_VERSION_1_1 {
            return Err("this PC's Vulkan is older than 1.1".into());
        }
        let api = record.api_version.max(vk::API_VERSION_1_1);
        let (app, engine) = (c_text(&record.app), c_text(&record.engine));
        let mut application = vk::ApplicationInfo::default();
        application.p_application_name = app.as_ptr();
        application.application_version = record.app_version;
        application.p_engine_name = engine.as_ptr();
        application.engine_version = record.engine_version;
        application.api_version = api;
        let mut info = vk::InstanceCreateInfo::default();
        info.p_application_info = &application;
        let instance =
            unsafe { entry.create_instance(&info, None) }.map_err(|e| format!("Vulkan couldn't start ({e})"))?;
        match unsafe { Context::open(&instance, luid, record, api) } {
            Ok((device, properties, pass2)) => {
                let (cache, template) = unsafe { seeded(&device, &properties, seeds) };
                let driver_version = properties.driver_version;
                let lost = AtomicBool::new(false);
                Ok(Context { _entry: entry, instance, device, cache, pass2, driver_version, template, lost })
            }
            Err(why) => {
                unsafe { instance.destroy_instance(None) };
                Err(why)
            }
        }
    }

    // Finds the graphics card by its LUID and makes the device on it, with its properties and second render pass call.
    unsafe fn open(
        instance: &ash::Instance,
        luid: u64,
        record: &records::Device,
        api: u32,
    ) -> Result<(ash::Device, vk::PhysicalDeviceProperties, Option<vk::PFN_vkCreateRenderPass2>), String> {
        let physicals = instance.enumerate_physical_devices().map_err(|e| format!("Vulkan lists no GPU ({e})"))?;
        let found = physicals.into_iter().find_map(|physical| {
            let mut id = vk::PhysicalDeviceIDProperties::default();
            let mut properties = vk::PhysicalDeviceProperties2::default();
            properties.p_next = (&mut id as *mut vk::PhysicalDeviceIDProperties).cast();
            instance.get_physical_device_properties2(physical, &mut properties);
            let ours = id.device_luid_valid != 0 && u64::from_le_bytes(id.device_luid) == luid;
            ours.then_some((physical, properties.properties))
        });
        let (physical, properties) = found.ok_or("Vulkan doesn't show the graphics card Peebify compiles for")?;
        let supported = instance
            .enumerate_device_extension_properties(physical)
            .map_err(|e| format!("Vulkan lists no device extensions ({e})"))?;
        let supported: Vec<String> = supported
            .iter()
            .filter_map(|p| p.extension_name_as_c_str().ok().map(|name| name.to_string_lossy().into_owned()))
            .collect();
        let names: Vec<CString> =
            record.extensions.iter().filter(|name| supported.contains(name)).map(|name| c_text(name)).collect();
        if names.len() < record.extensions.len() {
            let missing = record.extensions.len() - names.len();
            note(&format!("{missing} device extensions the game turned on aren't on this graphics card"));
        }
        let pointers: Vec<*const c_char> = names.iter().map(|name| name.as_ptr()).collect();
        let family = instance
            .get_physical_device_queue_family_properties(physical)
            .iter()
            .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .ok_or("the graphics card has no graphics queue")?;
        let priorities = [1.0f32];
        let mut queue = vk::DeviceQueueCreateInfo::default();
        queue.queue_family_index = family as u32;
        queue.queue_count = 1;
        queue.p_queue_priorities = priorities.as_ptr();
        let mut blocks = features(instance, physical, &record.features);
        let mut info = vk::DeviceCreateInfo::default();
        info.p_next = link(&mut blocks);
        info.queue_create_info_count = 1;
        info.p_queue_create_infos = &queue;
        info.enabled_extension_count = pointers.len() as u32;
        info.pp_enabled_extension_names = pointers.as_ptr();
        let device = instance
            .create_device(physical, &info, None)
            .map_err(|e| format!("the graphics driver couldn't make a Vulkan device like the game's ({e})"))?;
        let name = match api.min(properties.api_version) >= vk::API_VERSION_1_2 {
            true => c"vkCreateRenderPass2",
            false => c"vkCreateRenderPass2KHR",
        };
        let pass2 = instance
            .get_device_proc_addr(device.handle(), name.as_ptr())
            .map(|call| core::mem::transmute::<unsafe extern "system" fn(), vk::PFN_vkCreateRenderPass2>(call));
        Ok((device, properties, pass2))
    }

    // Tells whether the run can save Unity's cache file, which needs a Unity file to model its header on.
    pub fn saves(&self) -> bool {
        self.template.is_some() && self.cache != vk::PipelineCache::null()
    }

    // Writes the pipeline cache as Unity's cache file, through a part file so a cut write leaves the old one whole.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if self.cache == vk::PipelineCache::null() {
            return Err("the graphics driver made no pipeline cache".into());
        }
        let template = self.template.as_ref().ok_or("no Unity cache file was there to model it on")?;
        let data = unsafe { self.device.get_pipeline_cache_data(self.cache) }
            .map_err(|e| format!("the graphics driver gave no cache data ({e})"))?;
        let file = records::unity_file(template, self.driver_version, &data).ok_or("the cache grew past 4 GB")?;
        let part = path.with_extension("part");
        let write = || -> std::io::Result<()> {
            let mut out = std::fs::File::create(&part)?;
            out.write_all(&file)?;
            out.sync_all()?;
            drop(out);
            std::fs::rename(&part, path)
        };
        write().map_err(|e| format!("{} couldn't be written ({e})", path.display()))
    }

    // Notes a lost device and tells whether the result means the driver ran out of memory.
    fn starved(&self, result: vk::Result) -> bool {
        if result == vk::Result::ERROR_DEVICE_LOST {
            self.lost.store(true, Ordering::Release);
        }
        matches!(result, vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
    }

    // Turns a failed object create into its replay, starved when out of memory and unbuildable otherwise.
    fn unbuilt(&self, reason: Reason, result: vk::Result) -> Replay {
        match self.starved(result) {
            true => Replay::Starved(reason, code(result)),
            false => Replay::Unbuildable(reason, code(result)),
        }
    }
}

impl Drop for Context {
    // Destroys the cache, the device and the instance.
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_pipeline_cache(self.cache, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

// Makes the pipeline cache from every seed made on this card and driver, with the first Unity header found.
unsafe fn seeded(
    device: &ash::Device,
    properties: &vk::PhysicalDeviceProperties,
    seeds: &[PathBuf],
) -> (vk::PipelineCache, Option<Template>) {
    let ours = records::CacheHead {
        vendor: properties.vendor_id,
        device: properties.device_id,
        uuid: properties.pipeline_cache_uuid,
    };
    let skip = |seed: &Path, why: &str| {
        note(&format!("{} {why}, so the compile doesn't start from it", seed.display()));
    };
    let (mut cache, mut template) = (vk::PipelineCache::null(), None);
    for seed in seeds {
        let Ok(bytes) = std::fs::read(seed) else {
            continue;
        };
        let Some((head, _, data)) = records::unity_cache(&bytes) else {
            skip(seed, "isn't a whole Unity pipeline cache");
            continue;
        };
        template.get_or_insert(head);
        if records::cache_head(data) != Some(ours) {
            skip(seed, "was made for another graphics card or driver");
            continue;
        }
        let mut info = vk::PipelineCacheCreateInfo::default();
        info.initial_data_size = data.len();
        info.p_initial_data = data.as_ptr().cast();
        let Ok(made) = device.create_pipeline_cache(&info, None) else {
            skip(seed, "was refused by the graphics driver");
            continue;
        };
        if cache == vk::PipelineCache::null() {
            cache = made;
            continue;
        }
        if device.merge_pipeline_caches(cache, &[made]).is_err() {
            skip(seed, "couldn't be merged by the graphics driver");
        }
        device.destroy_pipeline_cache(made, None);
    }
    if cache == vk::PipelineCache::null() {
        cache = device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None).unwrap_or_default();
    }
    if template.is_none() {
        note("there is no Unity pipeline cache file yet, so the compile fills only the driver's own cache");
    }
    (cache, template)
}

// ------------ Fixed States ------------
// A pipeline's fixed-state blocks read back into Vulkan's structures, each list kept here while the create runs.
struct Words<'a>(&'a [u32]);

impl<'a> Words<'a> {
    // Takes the next word, or none past the end.
    fn next(&mut self) -> Option<u32> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }

    // Takes the next fixed number of words, or none past the end.
    fn array<const N: usize>(&mut self) -> Option<[u32; N]> {
        let (head, rest) = (self.0.get(..N)?, self.0.get(N..)?);
        self.0 = rest;
        head.try_into().ok()
    }

    // Takes the next words as they are, or none past the end.
    fn take(&mut self, n: usize) -> Option<&'a [u32]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }
}

// Reads a stencil face from its seven words.
fn stencil(w: [u32; 7]) -> vk::StencilOpState {
    vk::StencilOpState {
        fail_op: vk::StencilOp::from_raw(w[0] as i32),
        pass_op: vk::StencilOp::from_raw(w[1] as i32),
        depth_fail_op: vk::StencilOp::from_raw(w[2] as i32),
        compare_op: vk::CompareOp::from_raw(w[3] as i32),
        compare_mask: w[4],
        write_mask: w[5],
        reference: w[6],
    }
}

#[derive(Default)]
struct States {
    bindings: Vec<vk::VertexInputBindingDescription>,
    attributes: Vec<vk::VertexInputAttributeDescription>,
    viewports: Vec<vk::Viewport>,
    scissors: Vec<vk::Rect2D>,
    sample_mask: Vec<u32>,
    attachments: Vec<vk::PipelineColorBlendAttachmentState>,
    dynamics: Vec<vk::DynamicState>,
    formats: Vec<vk::Format>,
    vertex: Option<vk::PipelineVertexInputStateCreateInfo<'static>>,
    assembly: Option<vk::PipelineInputAssemblyStateCreateInfo<'static>>,
    tessellation: Option<vk::PipelineTessellationStateCreateInfo<'static>>,
    viewport: Option<vk::PipelineViewportStateCreateInfo<'static>>,
    raster: Option<vk::PipelineRasterizationStateCreateInfo<'static>>,
    multisample: Option<vk::PipelineMultisampleStateCreateInfo<'static>>,
    depth: Option<vk::PipelineDepthStencilStateCreateInfo<'static>>,
    blend: Option<vk::PipelineColorBlendStateCreateInfo<'static>>,
    dynamic: Option<vk::PipelineDynamicStateCreateInfo<'static>>,
    rendering: Option<vk::PipelineRenderingCreateInfo<'static>>,
}

// Points at the structure when there is one, else null.
fn pointer<T>(value: &Option<T>) -> *const T {
    value.as_ref().map_or(core::ptr::null(), |value| value as *const T)
}

impl States {
    // Reads every recorded block, or none when one is cut short.
    fn read(blocks: &[Option<Vec<u32>>; STATES]) -> Option<States> {
        let mut out = States::default();
        if let Some(words) = &blocks[records::VERTEX] {
            let mut w = Words(words);
            for _ in 0..w.next()? {
                let [binding, stride, rate] = w.array()?;
                let input_rate = vk::VertexInputRate::from_raw(rate as i32);
                out.bindings.push(vk::VertexInputBindingDescription { binding, stride, input_rate });
            }
            for _ in 0..w.next()? {
                let [location, binding, format, offset] = w.array()?;
                let format = vk::Format::from_raw(format as i32);
                out.attributes.push(vk::VertexInputAttributeDescription { location, binding, format, offset });
            }
            let mut info = vk::PipelineVertexInputStateCreateInfo::default();
            info.vertex_binding_description_count = out.bindings.len() as u32;
            info.p_vertex_binding_descriptions = out.bindings.as_ptr();
            info.vertex_attribute_description_count = out.attributes.len() as u32;
            info.p_vertex_attribute_descriptions = out.attributes.as_ptr();
            out.vertex = Some(info);
        }
        if let Some(words) = &blocks[records::ASSEMBLY] {
            let [topology, restart] = Words(words).array()?;
            let mut info = vk::PipelineInputAssemblyStateCreateInfo::default();
            info.topology = vk::PrimitiveTopology::from_raw(topology as i32);
            info.primitive_restart_enable = restart;
            out.assembly = Some(info);
        }
        if let Some(words) = &blocks[records::TESSELLATION] {
            let [points] = Words(words).array()?;
            let mut info = vk::PipelineTessellationStateCreateInfo::default();
            info.patch_control_points = points;
            out.tessellation = Some(info);
        }
        if let Some(words) = &blocks[records::VIEWPORT] {
            let mut w = Words(words);
            let [viewport_count, scissor_count, has_viewports] = w.array()?;
            for _ in 0..if has_viewports != 0 { viewport_count } else { 0 } {
                let [x, y, width, height, min_depth, max_depth] = w.array()?.map(f32::from_bits);
                out.viewports.push(vk::Viewport { x, y, width, height, min_depth, max_depth });
            }
            let has_scissors = w.next()?;
            for _ in 0..if has_scissors != 0 { scissor_count } else { 0 } {
                let [x, y, width, height] = w.array()?;
                let offset = vk::Offset2D { x: x as i32, y: y as i32 };
                out.scissors.push(vk::Rect2D { offset, extent: vk::Extent2D { width, height } });
            }
            let mut info = vk::PipelineViewportStateCreateInfo::default();
            info.viewport_count = viewport_count;
            info.scissor_count = scissor_count;
            if has_viewports != 0 {
                info.p_viewports = out.viewports.as_ptr();
            }
            if has_scissors != 0 {
                info.p_scissors = out.scissors.as_ptr();
            }
            out.viewport = Some(info);
        }
        if let Some(words) = &blocks[records::RASTER] {
            let [clamp, discard, polygon, cull, front, bias, constant, bias_clamp, slope, line] = Words(words).array()?;
            let mut info = vk::PipelineRasterizationStateCreateInfo::default();
            info.depth_clamp_enable = clamp;
            info.rasterizer_discard_enable = discard;
            info.polygon_mode = vk::PolygonMode::from_raw(polygon as i32);
            info.cull_mode = vk::CullModeFlags::from_raw(cull);
            info.front_face = vk::FrontFace::from_raw(front as i32);
            info.depth_bias_enable = bias;
            info.depth_bias_constant_factor = f32::from_bits(constant);
            info.depth_bias_clamp = f32::from_bits(bias_clamp);
            info.depth_bias_slope_factor = f32::from_bits(slope);
            info.line_width = f32::from_bits(line);
            out.raster = Some(info);
        }
        if let Some(words) = &blocks[records::MULTISAMPLE] {
            let mut w = Words(words);
            let [samples, shading, min_shading, to_coverage, to_one, has_mask] = w.array()?;
            if has_mask != 0 {
                out.sample_mask = w.take((samples as usize).div_ceil(32))?.to_vec();
            }
            let mut info = vk::PipelineMultisampleStateCreateInfo::default();
            info.rasterization_samples = vk::SampleCountFlags::from_raw(samples);
            info.sample_shading_enable = shading;
            info.min_sample_shading = f32::from_bits(min_shading);
            info.alpha_to_coverage_enable = to_coverage;
            info.alpha_to_one_enable = to_one;
            if has_mask != 0 {
                info.p_sample_mask = out.sample_mask.as_ptr();
            }
            out.multisample = Some(info);
        }
        if let Some(words) = &blocks[records::DEPTH] {
            let mut w = Words(words);
            let [test, write, compare, bounds, stencil_test] = w.array()?;
            let (front, back) = (stencil(w.array()?), stencil(w.array()?));
            let [min, max] = w.array()?.map(f32::from_bits);
            let mut info = vk::PipelineDepthStencilStateCreateInfo::default();
            info.depth_test_enable = test;
            info.depth_write_enable = write;
            info.depth_compare_op = vk::CompareOp::from_raw(compare as i32);
            info.depth_bounds_test_enable = bounds;
            info.stencil_test_enable = stencil_test;
            info.front = front;
            info.back = back;
            info.min_depth_bounds = min;
            info.max_depth_bounds = max;
            out.depth = Some(info);
        }
        if let Some(words) = &blocks[records::BLEND] {
            let mut w = Words(words);
            let [logic_enable, logic_op, count] = w.array()?;
            for _ in 0..count {
                let [enable, src_color, dst_color, color_op, src_alpha, dst_alpha, alpha_op, mask] = w.array()?;
                out.attachments.push(vk::PipelineColorBlendAttachmentState {
                    blend_enable: enable,
                    src_color_blend_factor: vk::BlendFactor::from_raw(src_color as i32),
                    dst_color_blend_factor: vk::BlendFactor::from_raw(dst_color as i32),
                    color_blend_op: vk::BlendOp::from_raw(color_op as i32),
                    src_alpha_blend_factor: vk::BlendFactor::from_raw(src_alpha as i32),
                    dst_alpha_blend_factor: vk::BlendFactor::from_raw(dst_alpha as i32),
                    alpha_blend_op: vk::BlendOp::from_raw(alpha_op as i32),
                    color_write_mask: vk::ColorComponentFlags::from_raw(mask),
                });
            }
            let mut info = vk::PipelineColorBlendStateCreateInfo::default();
            info.logic_op_enable = logic_enable;
            info.logic_op = vk::LogicOp::from_raw(logic_op as i32);
            info.attachment_count = out.attachments.len() as u32;
            info.p_attachments = out.attachments.as_ptr();
            info.blend_constants = w.array()?.map(f32::from_bits);
            out.blend = Some(info);
        }
        if let Some(words) = &blocks[records::DYNAMIC] {
            let mut w = Words(words);
            let count = w.next()? as usize;
            out.dynamics = w.take(count)?.iter().map(|state| vk::DynamicState::from_raw(*state as i32)).collect();
            let mut info = vk::PipelineDynamicStateCreateInfo::default();
            info.dynamic_state_count = out.dynamics.len() as u32;
            info.p_dynamic_states = out.dynamics.as_ptr();
            out.dynamic = Some(info);
        }
        if let Some(words) = &blocks[records::RENDERING] {
            let mut w = Words(words);
            let [view_mask, count] = w.array()?;
            out.formats = w.take(count as usize)?.iter().map(|format| vk::Format::from_raw(*format as i32)).collect();
            let [depth, stencil] = w.array()?;
            let mut info = vk::PipelineRenderingCreateInfo::default();
            info.view_mask = view_mask;
            info.color_attachment_count = out.formats.len() as u32;
            info.p_color_attachment_formats = out.formats.as_ptr();
            info.depth_attachment_format = vk::Format::from_raw(depth as i32);
            info.stencil_attachment_format = vk::Format::from_raw(stencil as i32);
            out.rendering = Some(info);
        }
        Some(out)
    }
}

// ------------ Layouts And Render Passes ------------
// Samplers, set layouts, pipeline layouts and render passes are made once per worker and kept until it closes.
enum Object {
    Sampler(vk::Sampler),
    Set(vk::DescriptorSetLayout),
    Layout(vk::PipelineLayout),
    Pass(vk::RenderPass),
}

// Creates a sampler from its recorded settings.
unsafe fn sampler(context: &Context, w: &records::Sampler) -> Result<vk::Sampler, Replay> {
    let mut reduction = vk::SamplerReductionModeCreateInfo::default();
    reduction.reduction_mode = vk::SamplerReductionMode::from_raw(w[16] as i32);
    let mut info = vk::SamplerCreateInfo::default();
    if w[16] != records::NO_REDUCTION {
        info.p_next = (&reduction as *const vk::SamplerReductionModeCreateInfo).cast();
    }
    info.flags = vk::SamplerCreateFlags::from_raw(w[0]);
    info.mag_filter = vk::Filter::from_raw(w[1] as i32);
    info.min_filter = vk::Filter::from_raw(w[2] as i32);
    info.mipmap_mode = vk::SamplerMipmapMode::from_raw(w[3] as i32);
    info.address_mode_u = vk::SamplerAddressMode::from_raw(w[4] as i32);
    info.address_mode_v = vk::SamplerAddressMode::from_raw(w[5] as i32);
    info.address_mode_w = vk::SamplerAddressMode::from_raw(w[6] as i32);
    info.mip_lod_bias = f32::from_bits(w[7]);
    info.anisotropy_enable = w[8];
    info.max_anisotropy = f32::from_bits(w[9]);
    info.compare_enable = w[10];
    info.compare_op = vk::CompareOp::from_raw(w[11] as i32);
    info.min_lod = f32::from_bits(w[12]);
    info.max_lod = f32::from_bits(w[13]);
    info.border_color = vk::BorderColor::from_raw(w[14] as i32);
    info.unnormalized_coordinates = w[15];
    context.device.create_sampler(&info, None).map_err(|e| context.unbuilt(Reason::Layout, e))
}

// Creates a pipeline layout with its set layouts and their immutable samplers, keeping each object made.
unsafe fn pipeline_layout(
    context: &Context,
    objects: &mut Vec<Object>,
    layout: &records::PipelineLayout,
) -> Result<vk::PipelineLayout, Replay> {
    let mut sets = Vec::with_capacity(layout.sets.len());
    for set in &layout.sets {
        let mut samplers: Vec<Vec<vk::Sampler>> = Vec::with_capacity(set.bindings.len());
        for binding in &set.bindings {
            let mut made = Vec::with_capacity(binding.samplers.len());
            for words in &binding.samplers {
                let one = sampler(context, words)?;
                objects.push(Object::Sampler(one));
                made.push(one);
            }
            samplers.push(made);
        }
        let bindings: Vec<vk::DescriptorSetLayoutBinding> = set
            .bindings
            .iter()
            .zip(&samplers)
            .map(|(b, immutable)| {
                let mut out = vk::DescriptorSetLayoutBinding::default();
                out.binding = b.binding;
                out.descriptor_type = vk::DescriptorType::from_raw(b.kind as i32);
                out.descriptor_count = b.count;
                out.stage_flags = vk::ShaderStageFlags::from_raw(b.stages);
                if !immutable.is_empty() {
                    out.p_immutable_samplers = immutable.as_ptr();
                }
                out
            })
            .collect();
        let flags: Vec<vk::DescriptorBindingFlags> =
            set.bindings.iter().map(|b| vk::DescriptorBindingFlags::from_raw(b.flags)).collect();
        let mut binding_flags = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default();
        binding_flags.binding_count = flags.len() as u32;
        binding_flags.p_binding_flags = flags.as_ptr();
        let mut info = vk::DescriptorSetLayoutCreateInfo::default();
        if set.bindings.iter().any(|b| b.flags != 0) {
            info.p_next = (&binding_flags as *const vk::DescriptorSetLayoutBindingFlagsCreateInfo).cast();
        }
        info.flags = vk::DescriptorSetLayoutCreateFlags::from_raw(set.flags);
        info.binding_count = bindings.len() as u32;
        info.p_bindings = bindings.as_ptr();
        let made =
            context.device.create_descriptor_set_layout(&info, None).map_err(|e| context.unbuilt(Reason::Layout, e))?;
        objects.push(Object::Set(made));
        sets.push(made);
    }
    let push: Vec<vk::PushConstantRange> = layout
        .push
        .iter()
        .map(|[stages, offset, size]| vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::from_raw(*stages),
            offset: *offset,
            size: *size,
        })
        .collect();
    let mut info = vk::PipelineLayoutCreateInfo::default();
    info.flags = vk::PipelineLayoutCreateFlags::from_raw(layout.flags);
    info.set_layout_count = sets.len() as u32;
    info.p_set_layouts = sets.as_ptr();
    info.push_constant_range_count = push.len() as u32;
    info.p_push_constant_ranges = push.as_ptr();
    let made = context.device.create_pipeline_layout(&info, None).map_err(|e| context.unbuilt(Reason::Layout, e))?;
    objects.push(Object::Layout(made));
    Ok(made)
}

// Creates a render pass through the call the game made it with, the first form or the second.
unsafe fn render_pass(context: &Context, pass: &records::RenderPass) -> Result<vk::RenderPass, Replay> {
    let made = match pass.version {
        1 => render_pass1(context, pass),
        _ => match context.pass2 {
            Some(create) => render_pass2(context, create, pass),
            None => return Err(Replay::Unbuildable(Reason::Unsupported, 0)),
        },
    };
    made.map_err(|e| context.unbuilt(Reason::Pipeline, e))
}

// Creates a first-form render pass from its record.
unsafe fn render_pass1(context: &Context, pass: &records::RenderPass) -> Result<vk::RenderPass, vk::Result> {
    let attachments: Vec<vk::AttachmentDescription> = pass
        .attachments
        .iter()
        .map(|a| vk::AttachmentDescription {
            flags: vk::AttachmentDescriptionFlags::from_raw(a[0]),
            format: vk::Format::from_raw(a[1] as i32),
            samples: vk::SampleCountFlags::from_raw(a[2]),
            load_op: vk::AttachmentLoadOp::from_raw(a[3] as i32),
            store_op: vk::AttachmentStoreOp::from_raw(a[4] as i32),
            stencil_load_op: vk::AttachmentLoadOp::from_raw(a[5] as i32),
            stencil_store_op: vk::AttachmentStoreOp::from_raw(a[6] as i32),
            initial_layout: vk::ImageLayout::from_raw(a[7] as i32),
            final_layout: vk::ImageLayout::from_raw(a[8] as i32),
        })
        .collect();
    let reference = |r: &records::Reference| vk::AttachmentReference {
        attachment: r[0],
        layout: vk::ImageLayout::from_raw(r[1] as i32),
    };
    let refs: Vec<[Vec<vk::AttachmentReference>; 4]> = pass
        .subpasses
        .iter()
        .map(|s| {
            let list = |items: &[records::Reference]| items.iter().map(reference).collect::<Vec<_>>();
            [list(&s.inputs), list(&s.colors), list(&s.resolves), list(s.depth.as_slice())]
        })
        .collect();
    let subpasses: Vec<vk::SubpassDescription> = pass
        .subpasses
        .iter()
        .zip(&refs)
        .map(|(s, [inputs, colors, resolves, depth])| {
            let mut out = vk::SubpassDescription::default();
            out.flags = vk::SubpassDescriptionFlags::from_raw(s.flags);
            out.pipeline_bind_point = vk::PipelineBindPoint::from_raw(s.bind_point as i32);
            out.input_attachment_count = inputs.len() as u32;
            out.p_input_attachments = inputs.as_ptr();
            out.color_attachment_count = colors.len() as u32;
            out.p_color_attachments = colors.as_ptr();
            if !resolves.is_empty() {
                out.p_resolve_attachments = resolves.as_ptr();
            }
            out.p_depth_stencil_attachment = depth.first().map_or(core::ptr::null(), |d| d as *const _);
            out.preserve_attachment_count = s.preserve.len() as u32;
            out.p_preserve_attachments = s.preserve.as_ptr();
            out
        })
        .collect();
    let dependencies: Vec<vk::SubpassDependency> = pass
        .dependencies
        .iter()
        .map(|d| vk::SubpassDependency {
            src_subpass: d[0],
            dst_subpass: d[1],
            src_stage_mask: vk::PipelineStageFlags::from_raw(d[2]),
            dst_stage_mask: vk::PipelineStageFlags::from_raw(d[3]),
            src_access_mask: vk::AccessFlags::from_raw(d[4]),
            dst_access_mask: vk::AccessFlags::from_raw(d[5]),
            dependency_flags: vk::DependencyFlags::from_raw(d[6]),
        })
        .collect();
    let mut info = vk::RenderPassCreateInfo::default();
    info.flags = vk::RenderPassCreateFlags::from_raw(pass.flags);
    info.attachment_count = attachments.len() as u32;
    info.p_attachments = attachments.as_ptr();
    info.subpass_count = subpasses.len() as u32;
    info.p_subpasses = subpasses.as_ptr();
    info.dependency_count = dependencies.len() as u32;
    info.p_dependencies = dependencies.as_ptr();
    context.device.create_render_pass(&info, None)
}

// Creates a second-form render pass from its record through the call given.
unsafe fn render_pass2(
    context: &Context,
    create: vk::PFN_vkCreateRenderPass2,
    pass: &records::RenderPass,
) -> Result<vk::RenderPass, vk::Result> {
    let attachments: Vec<vk::AttachmentDescription2> = pass
        .attachments
        .iter()
        .map(|a| {
            let mut out = vk::AttachmentDescription2::default();
            out.flags = vk::AttachmentDescriptionFlags::from_raw(a[0]);
            out.format = vk::Format::from_raw(a[1] as i32);
            out.samples = vk::SampleCountFlags::from_raw(a[2]);
            out.load_op = vk::AttachmentLoadOp::from_raw(a[3] as i32);
            out.store_op = vk::AttachmentStoreOp::from_raw(a[4] as i32);
            out.stencil_load_op = vk::AttachmentLoadOp::from_raw(a[5] as i32);
            out.stencil_store_op = vk::AttachmentStoreOp::from_raw(a[6] as i32);
            out.initial_layout = vk::ImageLayout::from_raw(a[7] as i32);
            out.final_layout = vk::ImageLayout::from_raw(a[8] as i32);
            out
        })
        .collect();
    let reference = |r: &records::Reference| {
        let mut out = vk::AttachmentReference2::default();
        out.attachment = r[0];
        out.layout = vk::ImageLayout::from_raw(r[1] as i32);
        out.aspect_mask = vk::ImageAspectFlags::from_raw(r[2]);
        out
    };
    let refs: Vec<[Vec<vk::AttachmentReference2>; 4]> = pass
        .subpasses
        .iter()
        .map(|s| {
            let list = |items: &[records::Reference]| items.iter().map(reference).collect::<Vec<_>>();
            [list(&s.inputs), list(&s.colors), list(&s.resolves), list(s.depth.as_slice())]
        })
        .collect();
    let subpasses: Vec<vk::SubpassDescription2> = pass
        .subpasses
        .iter()
        .zip(&refs)
        .map(|(s, [inputs, colors, resolves, depth])| {
            let mut out = vk::SubpassDescription2::default();
            out.flags = vk::SubpassDescriptionFlags::from_raw(s.flags);
            out.pipeline_bind_point = vk::PipelineBindPoint::from_raw(s.bind_point as i32);
            out.view_mask = s.view_mask;
            out.input_attachment_count = inputs.len() as u32;
            out.p_input_attachments = inputs.as_ptr();
            out.color_attachment_count = colors.len() as u32;
            out.p_color_attachments = colors.as_ptr();
            if !resolves.is_empty() {
                out.p_resolve_attachments = resolves.as_ptr();
            }
            out.p_depth_stencil_attachment = depth.first().map_or(core::ptr::null(), |d| d as *const _);
            out.preserve_attachment_count = s.preserve.len() as u32;
            out.p_preserve_attachments = s.preserve.as_ptr();
            out
        })
        .collect();
    let dependencies: Vec<vk::SubpassDependency2> = pass
        .dependencies
        .iter()
        .map(|d| {
            let mut out = vk::SubpassDependency2::default();
            out.src_subpass = d[0];
            out.dst_subpass = d[1];
            out.src_stage_mask = vk::PipelineStageFlags::from_raw(d[2]);
            out.dst_stage_mask = vk::PipelineStageFlags::from_raw(d[3]);
            out.src_access_mask = vk::AccessFlags::from_raw(d[4]);
            out.dst_access_mask = vk::AccessFlags::from_raw(d[5]);
            out.dependency_flags = vk::DependencyFlags::from_raw(d[6]);
            out.view_offset = d[7] as i32;
            out
        })
        .collect();
    let mut info = vk::RenderPassCreateInfo2::default();
    info.flags = vk::RenderPassCreateFlags::from_raw(pass.flags);
    info.attachment_count = attachments.len() as u32;
    info.p_attachments = attachments.as_ptr();
    info.subpass_count = subpasses.len() as u32;
    info.p_subpasses = subpasses.as_ptr();
    info.dependency_count = dependencies.len() as u32;
    info.p_dependencies = dependencies.as_ptr();
    info.correlated_view_mask_count = pass.correlated.len() as u32;
    info.p_correlated_view_masks = pass.correlated.as_ptr();
    let mut made = vk::RenderPass::null();
    match create(context.device.handle(), &info, core::ptr::null(), &mut made) {
        vk::Result::SUCCESS => Ok(made),
        failed => Err(failed),
    }
}

// ------------ Stages ------------
// Each pipeline makes its own shader modules from the recording's SPIR-V and destroys them right after, so a worker
// never holds every module of a game at once.
struct Stages<'a> {
    context: &'a Context,
    given: &'a [records::Stage],
    modules: Vec<vk::ShaderModule>,
    names: Vec<CString>,
    maps: Vec<Vec<vk::SpecializationMapEntry>>,
    specs: Vec<vk::SpecializationInfo<'static>>,
}

impl<'a> Stages<'a> {
    // Makes each stage's module and keeps its entry point and specialization for the create.
    unsafe fn new(
        context: &'a Context,
        given: &'a [records::Stage],
        blobs: &HashMap<Key, &[u8]>,
    ) -> Result<Stages<'a>, Replay> {
        let (modules, names, maps, specs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut stages = Stages { context, given, modules, names, maps, specs };
        for stage in given {
            let bytes = blobs.get(&stage.module).ok_or(MISSING)?;
            if !records::is_spirv(bytes) {
                return Err(Replay::Unbuildable(Reason::Shader, 0));
            }
            let words: Vec<u32> =
                bytes.chunks_exact(4).map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]])).collect();
            let mut info = vk::ShaderModuleCreateInfo::default();
            info.code_size = bytes.len();
            info.p_code = words.as_ptr();
            let module =
                context.device.create_shader_module(&info, None).map_err(|e| context.unbuilt(Reason::Shader, e))?;
            stages.modules.push(module);
            stages.names.push(CString::new(stage.entry.as_str()).map_err(|_| DAMAGED)?);
            let map = stage.map.iter().map(|[constant_id, offset, size]| vk::SpecializationMapEntry {
                constant_id: *constant_id,
                offset: *offset,
                size: *size as usize,
            });
            stages.maps.push(map.collect());
        }
        for (stage, map) in given.iter().zip(&stages.maps) {
            let mut spec = vk::SpecializationInfo::default();
            spec.map_entry_count = map.len() as u32;
            spec.p_map_entries = map.as_ptr();
            spec.data_size = stage.data.len();
            spec.p_data = stage.data.as_ptr().cast();
            stages.specs.push(spec);
        }
        Ok(stages)
    }

    // Describes each stage for a create, pointing at the modules, names and specializations held here.
    fn infos(&self) -> Vec<vk::PipelineShaderStageCreateInfo<'static>> {
        let held = self.given.iter().zip(&self.modules).zip(&self.names).zip(&self.specs);
        held.map(|(((stage, module), name), spec)| {
            let mut info = vk::PipelineShaderStageCreateInfo::default();
            info.flags = vk::PipelineShaderStageCreateFlags::from_raw(stage.flags);
            info.stage = vk::ShaderStageFlags::from_raw(stage.stage);
            info.module = *module;
            info.p_name = name.as_ptr();
            if !stage.map.is_empty() || !stage.data.is_empty() {
                info.p_specialization_info = spec;
            }
            info
        })
        .collect()
    }
}

impl Drop for Stages<'_> {
    // Destroys the stages' shader modules.
    fn drop(&mut self) {
        for module in &self.modules {
            unsafe { self.context.device.destroy_shader_module(*module, None) };
        }
    }
}

// ------------ The Replayer ------------
// One worker's side of the run: its own layouts and render passes on the shared device, each pipeline created through
// the shared cache and destroyed at once.
pub struct Replayer {
    context: Arc<Context>,
    layouts: HashMap<Key, Result<vk::PipelineLayout, Replay>>,
    passes: HashMap<Key, Result<vk::RenderPass, Replay>>,
    objects: Vec<Object>,
}

// Returns the kept result for the key, or makes it and keeps it unless the driver ran out of memory.
fn kept<T: Copy>(
    known: &mut HashMap<Key, Result<T, Replay>>,
    key: &Key,
    make: impl FnOnce() -> Result<T, Replay>,
) -> Result<T, Replay> {
    if let Some(known) = known.get(key) {
        return *known;
    }
    let made = make();
    if !matches!(made, Err(Replay::Starved(..))) {
        known.insert(*key, made);
    }
    made
}

impl Replayer {
    // Makes a worker's replayer on the shared device, at below-normal priority when asked.
    pub fn new(context: Arc<Context>, below_normal: bool) -> Replayer {
        if below_normal {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
        }
        Replayer { context, layouts: HashMap::new(), passes: HashMap::new(), objects: Vec::new() }
    }

    // Replays one Vulkan record and tells whether it was created, refused or unbuildable.
    pub fn replay(&mut self, item: &Record, blobs: &HashMap<Key, &[u8]>) -> Replay {
        let made = match item {
            Record::VkGraphics(pipeline) => self.graphics(pipeline, blobs),
            Record::VkCompute(pipeline) => self.compute(pipeline, blobs),
            _ => Err(DAMAGED),
        };
        made.err().unwrap_or(Replay::Created)
    }

    // Returns the lost-device code when the shared device was lost, or nothing.
    pub fn lost(&self) -> Option<u32> {
        self.context.lost.load(Ordering::Acquire).then_some(code(vk::Result::ERROR_DEVICE_LOST))
    }

    // Creates or reuses the pipeline layout for the key.
    fn layout(&mut self, key: &Key, blobs: &HashMap<Key, &[u8]>) -> Result<vk::PipelineLayout, Replay> {
        let (context, objects) = (&self.context, &mut self.objects);
        kept(&mut self.layouts, key, || {
            let bytes = blobs.get(key).ok_or(MISSING)?;
            let layout = records::PipelineLayout::decode(bytes).ok_or(DAMAGED)?;
            unsafe { pipeline_layout(context, objects, &layout) }
        })
    }

    // Creates or reuses the render pass for the key.
    fn pass(&mut self, key: &Key, blobs: &HashMap<Key, &[u8]>) -> Result<vk::RenderPass, Replay> {
        let (context, objects) = (&self.context, &mut self.objects);
        kept(&mut self.passes, key, || {
            let bytes = blobs.get(key).ok_or(MISSING)?;
            let pass = records::RenderPass::decode(bytes).ok_or(DAMAGED)?;
            let made = unsafe { render_pass(context, &pass) }?;
            objects.push(Object::Pass(made));
            Ok(made)
        })
    }

    // Destroys what a create made and turns its result into the replay it counts as.
    fn settle(&self, made: Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>) -> Result<(), Replay> {
        let (pipelines, result) = match made {
            Ok(pipelines) => (pipelines, vk::Result::SUCCESS),
            Err((pipelines, result)) => (pipelines, result),
        };
        for pipeline in pipelines.into_iter().filter(|pipeline| *pipeline != vk::Pipeline::null()) {
            unsafe { self.context.device.destroy_pipeline(pipeline, None) };
        }
        match result {
            vk::Result::SUCCESS => Ok(()),
            failed if self.context.starved(failed) => Err(Replay::Starved(Reason::Pipeline, code(failed))),
            failed => Err(Replay::Refused(Reason::Pipeline, code(failed))),
        }
    }

    // Creates the recorded graphics pipeline through the shared cache and destroys it at once.
    fn graphics(&mut self, pipeline: &records::Graphics, blobs: &HashMap<Key, &[u8]>) -> Result<(), Replay> {
        if pipeline.layout == NONE {
            return Err(DAMAGED);
        }
        let layout = self.layout(&pipeline.layout, blobs)?;
        let pass = match pipeline.render_pass == NONE {
            true => vk::RenderPass::null(),
            false => self.pass(&pipeline.render_pass, blobs)?,
        };
        let states = States::read(&pipeline.states).ok_or(DAMAGED)?;
        let context = &self.context;
        let stages = unsafe { Stages::new(context, &pipeline.stages, blobs) }?;
        let infos = stages.infos();
        let mut info = vk::GraphicsPipelineCreateInfo::default();
        if let Some(rendering) = states.rendering.as_ref() {
            info.p_next = (rendering as *const vk::PipelineRenderingCreateInfo).cast();
        }
        info.flags = vk::PipelineCreateFlags::from_raw(pipeline.flags);
        info.stage_count = infos.len() as u32;
        info.p_stages = infos.as_ptr();
        info.p_vertex_input_state = pointer(&states.vertex);
        info.p_input_assembly_state = pointer(&states.assembly);
        info.p_tessellation_state = pointer(&states.tessellation);
        info.p_viewport_state = pointer(&states.viewport);
        info.p_rasterization_state = pointer(&states.raster);
        info.p_multisample_state = pointer(&states.multisample);
        info.p_depth_stencil_state = pointer(&states.depth);
        info.p_color_blend_state = pointer(&states.blend);
        info.p_dynamic_state = pointer(&states.dynamic);
        info.layout = layout;
        info.render_pass = pass;
        info.subpass = pipeline.subpass;
        info.base_pipeline_index = -1;
        let made = unsafe { context.device.create_graphics_pipelines(context.cache, &[info], None) };
        self.settle(made)
    }

    // Creates the recorded compute pipeline through the shared cache and destroys it at once.
    fn compute(&mut self, pipeline: &records::Compute, blobs: &HashMap<Key, &[u8]>) -> Result<(), Replay> {
        if pipeline.layout == NONE {
            return Err(DAMAGED);
        }
        let layout = self.layout(&pipeline.layout, blobs)?;
        let context = &self.context;
        let stages = unsafe { Stages::new(context, core::slice::from_ref(&pipeline.stage), blobs) }?;
        let stage = *stages.infos().first().ok_or(DAMAGED)?;
        let mut info = vk::ComputePipelineCreateInfo::default();
        info.flags = vk::PipelineCreateFlags::from_raw(pipeline.flags);
        info.stage = stage;
        info.layout = layout;
        info.base_pipeline_index = -1;
        let made = unsafe { context.device.create_compute_pipelines(context.cache, &[info], None) };
        self.settle(made)
    }
}

impl Drop for Replayer {
    // Destroys the worker's render passes, layouts and samplers, newest first.
    fn drop(&mut self) {
        let device = &self.context.device;
        for object in self.objects.drain(..).rev() {
            unsafe {
                match object {
                    Object::Sampler(sampler) => device.destroy_sampler(sampler, None),
                    Object::Set(set) => device.destroy_descriptor_set_layout(set, None),
                    Object::Layout(layout) => device.destroy_pipeline_layout(layout, None),
                    Object::Pass(pass) => device.destroy_render_pass(pass, None),
                }
            }
        }
    }
}
