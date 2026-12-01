# FloatPlay Bundled GLSL Shaders

Place optional upscaling and restoration `.glsl` shader files in this directory so `mpv_bridge::resolve_shader_paths` and `libmpv` (`glsl-shaders`) can load them at runtime.

Both nested preset subdirectories (recommended) and flat filenames directly inside `shaders/` are supported by `mpv_bridge::resolve_shader_paths`.

## Preset Directory Layout

### `anime4k-fast/` (`ShaderPreset::Anime4kFast` / `"anime4k-fast"`)
- `Anime4K_Clamp_Highlights.glsl`
- `Anime4K_Restore_CNN_M.glsl`
- `Anime4K_Upscale_CNN_x2_M.glsl`

### `anime4k-hq/` (`ShaderPreset::Anime4kHq` / `"anime4k-hq"`)
- `Anime4K_Clamp_Highlights.glsl`
- `Anime4K_Restore_CNN_VL.glsl`
- `Anime4K_Upscale_CNN_x2_VL.glsl`
- `Anime4K_AutoDownscalePre_x2.glsl`
- `Anime4K_AutoDownscalePre_x4.glsl`
- `Anime4K_Upscale_CNN_x2_M.glsl`

### `fsr/` (`ShaderPreset::Fsr` / `"fsr"`)
- `FSR.glsl`

### `fsrcnnx/` (`ShaderPreset::Fsrcnnx` / `"fsrcnnx"`)
- `FSRCNNX_x2_8-0-4-1.glsl`

## Runtime Discovery Order

At runtime, the desktop host probes for the `shaders/` directory in:
1. `<resource_dir>/shaders` (installed MSI / NSIS bundle)
2. `<exe_dir>/shaders` and `<exe_dir>/resources/shaders`
3. `<app_data_dir>/shaders`
4. Development fallback `apps/desktop/src-tauri/shaders` / `shaders`
