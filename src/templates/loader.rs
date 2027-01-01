use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::embedded;
use super::manifest::{ParamDef, ParamType, TemplateManifest};

pub struct LoadedTemplate {
    pub manifest: TemplateManifest,
    pub fragment_shader: String,
}

/// Search user assets before assets next to the executable and source tree.
/// Returning every directory allows a partial user collection to coexist with
/// installed and embedded templates.
fn resource_dirs(resource: &str) -> Result<Vec<PathBuf>> {
    let cwd = std::env::current_dir().context("Failed to locate current directory")?;
    Ok(search_directories(
        resource,
        &cwd,
        std::env::current_exe().ok().as_deref(),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    ))
}

fn search_directories(
    resource: &str,
    cwd: &Path,
    executable: Option<&Path>,
    manifest_dir: &Path,
) -> Vec<PathBuf> {
    let mut dirs = vec![cwd.join(resource)];
    if let Some(parent) = executable.and_then(Path::parent) {
        for ancestor in parent.ancestors().take(3) {
            dirs.push(ancestor.join(resource));
        }
    }
    dirs.push(manifest_dir.join(resource));
    let mut seen = BTreeSet::new();
    dirs.retain(|dir| dir.is_dir() && seen.insert(dir.clone()));
    dirs
}

fn filesystem_template_names(dirs: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().join("manifest.json").is_file() {
                if let Some(name) = entry.file_name().to_str() {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

pub fn list_templates() -> Result<Vec<String>> {
    let mut names = filesystem_template_names(&resource_dirs("templates")?)?;
    names.extend(
        embedded::embedded_templates()
            .iter()
            .map(|(name, _)| (*name).to_owned()),
    );
    Ok(names.into_iter().collect())
}

/// Explicit paths do not depend on any installation directory being present.
fn resolve_template_dir(name: &str, cwd: &Path, dirs: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(name);
    let direct = cwd.join(path);
    if path.is_absolute() || path.components().count() > 1 {
        return direct.is_dir().then_some(direct);
    }
    if direct.join("manifest.json").is_file() {
        return Some(direct);
    }
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|dir| dir.is_dir())
}

pub fn load_template(name: &str) -> Result<LoadedTemplate> {
    // Try filesystem first
    if let Some(loaded) = try_load_template_fs(name)? {
        return Ok(loaded);
    }

    // Fall back to embedded
    load_template_embedded(name)
}

fn try_load_template_fs(name: &str) -> Result<Option<LoadedTemplate>> {
    let cwd = std::env::current_dir().context("Failed to locate current directory")?;
    let Some(template_dir) = resolve_template_dir(name, &cwd, &resource_dirs("templates")?) else {
        return Ok(None);
    };
    load_template_dir(&template_dir).map(Some)
}

fn load_template_dir(template_dir: &Path) -> Result<LoadedTemplate> {
    let manifest_path = template_dir.join("manifest.json");
    let manifest_str = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("Failed to read manifest: {}", manifest_path.display()))?;
    let manifest: TemplateManifest = serde_json::from_str(&manifest_str)
        .with_context(|| format!("Failed to parse manifest: {}", manifest_path.display()))?;
    warn_unknown_manifest_keys(
        &manifest,
        &template_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );

    validate_shader_support(&manifest)?;
    let fragment_path = template_dir.join(&manifest.shaders.fragment);
    let fragment_raw = std::fs::read_to_string(&fragment_path)
        .with_context(|| format!("Failed to read shader: {}", fragment_path.display()))?;
    let fragment_shader = preprocess_imports(&fragment_raw)?;

    Ok(LoadedTemplate {
        manifest,
        fragment_shader,
    })
}

fn load_template_embedded(name: &str) -> Result<LoadedTemplate> {
    let tmpl = embedded::embedded_templates()
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| t);

    let tmpl = match tmpl {
        Some(t) => t,
        None => {
            anyhow::bail!(
                "Template '{}' not found. Available templates: {:?}",
                name,
                list_templates().unwrap_or_default()
            );
        }
    };

    let manifest: TemplateManifest = serde_json::from_str(tmpl.manifest_json)
        .with_context(|| format!("Failed to parse embedded manifest for '{}'", name))?;
    warn_unknown_manifest_keys(&manifest, name);
    validate_shader_support(&manifest)?;

    let fragment_shader = preprocess_imports(tmpl.fragment_wgsl)?;

    Ok(LoadedTemplate {
        manifest,
        fragment_shader,
    })
}

fn validate_shader_support(manifest: &TemplateManifest) -> Result<()> {
    if let Some(palette) = &manifest.palette {
        crate::render::scene::Palette::parse(palette)
            .with_context(|| format!("Invalid palette in template '{}'", manifest.name))?;
    }
    anyhow::ensure!(
        manifest.shaders.compute.is_none(),
        "Template '{}' declares a compute shader, but compute dispatch is not supported",
        manifest.name
    );
    Ok(())
}

pub fn load_shared_shader(relative_path: &str) -> Result<String> {
    // Try filesystem first
    for dir in resource_dirs("shaders")? {
        let path = dir.join(relative_path);
        if path.exists() {
            return std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read shared shader: {}", path.display()));
        }
    }

    // Fall back to embedded
    load_shared_shader_embedded(relative_path)
}

fn load_shared_shader_embedded(relative_path: &str) -> Result<String> {
    embedded::embedded_shared_shader(relative_path)
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("Shared shader '{}' not found", relative_path))
}

/// Process `// #import "filename.wgsl"` directives by replacing them with shared shader contents.
pub fn preprocess_imports(shader_src: &str) -> Result<String> {
    preprocess_imports_with(shader_src, load_shared_shader)
}

fn preprocess_imports_with(
    shader_src: &str,
    mut load_shared: impl FnMut(&str) -> Result<String>,
) -> Result<String> {
    let mut result = String::with_capacity(shader_src.len());
    for line in shader_src.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("// #import \"") {
            if let Some(filename) = rest.strip_suffix('"') {
                let shared = load_shared(filename)?;
                result.push_str(&shared);
                result.push('\n');
                continue;
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    Ok(result)
}

/// Inject template parameters as WGSL const declarations prepended to the
/// shader source.
///
/// Invalid `--param` values used to fall back to manifest defaults silently
/// and unknown override keys were dropped without any feedback, so a typo
/// produced a video that quietly ignored the request. Parsing is now strict:
/// an unknown key, an unparsable value, or an out-of-i32-range integer throws
/// an error naming the offending key. Manifest-declared `min`/`max` clamps,
/// which were deserialized but dead, are now enforced to keep overrides inside
/// what the shader was designed for.
pub fn inject_params(
    shader_src: &str,
    manifest: &TemplateManifest,
    overrides: &HashMap<String, String>,
) -> Result<String> {
    for key in overrides.keys() {
        validate_wgsl_identifier(key)?;
        if !manifest.parameters.contains_key(key.as_str()) {
            let mut known: Vec<&str> = manifest.parameters.keys().map(|k| k.as_str()).collect();
            known.sort_unstable();
            anyhow::bail!(
                "Unknown template parameter '{key}'. Declared parameters: {}",
                if known.is_empty() {
                    "(this template declares none)".to_string()
                } else {
                    known.join(", ")
                }
            );
        }
        validate_wgsl_identifier(key)?;
    }

    // Manifest keys must be valid WGSL identifiers even without overrides, so
    // a declaration like "bar count" fails at load time, not at shader compile.
    for name in manifest.parameters.keys() {
        validate_wgsl_identifier(name)
            .with_context(|| format!("Template declares an invalid parameter name '{name}'"))?;
    }

    let mut consts = String::from("// Template parameters\n");

    for (name, param_def) in &manifest.parameters {
        let upper_name = name.to_uppercase();
        let value = overrides.get(name.as_str());

        match param_def.param_type {
            ParamType::Int => {
                let v: i64 = match value {
                    Some(v) => v.parse().with_context(|| {
                        format!("Invalid --param {name}={v}: expected an integer")
                    })?,
                    None => param_def.default.as_i64().unwrap_or(0),
                };
                let clamped = manifest_clamp(param_def, v as f64, name);
                if !(i32::MIN as f64..=i32::MAX as f64).contains(&clamped) {
                    anyhow::bail!(
                        "--param {name}={} is outside the i32 range after manifest clamping",
                        clamped as i64
                    );
                }
                consts.push_str(&format!(
                    "const PARAM_{}: i32 = {};\n",
                    upper_name, clamped as i64
                ));
            }
            ParamType::Float => {
                let v: f64 = match value {
                    Some(v) => v
                        .parse()
                        .with_context(|| format!("Invalid --param {name}={v}: expected a float"))?,
                    None => param_def.default.as_f64().unwrap_or(0.0),
                };
                let clamped = manifest_clamp(param_def, v, name);
                if !clamped.is_finite() {
                    anyhow::bail!("--param {name}={v} is not a finite float");
                }
                consts.push_str(&format!(
                    "const PARAM_{}: f32 = {:.6};\n",
                    upper_name, clamped
                ));
            }
            ParamType::Bool => {
                let v = match value.map(String::as_str) {
                    Some("true" | "1") => true,
                    Some("false" | "0") => false,
                    Some(other) => anyhow::bail!(
                        "Invalid --param {name}={other}: expected true/false (or 1/0)"
                    ),
                    None => param_def.default.as_bool().unwrap_or(false),
                };
                consts.push_str(&format!(
                    "const PARAM_{}: i32 = {};\n",
                    upper_name,
                    if v { 1 } else { 0 }
                ));
            }
            ParamType::Color => {
                let (r, g, b) = if let Some(v) = value {
                    let parts: Vec<f64> = v
                        .split(':')
                        .map(|part| {
                            part.trim().parse().with_context(|| {
                                format!("Invalid --param {name}={v}: expected r:g:b floats")
                            })
                        })
                        .collect::<Result<Vec<f64>>>()?;
                    if parts.len() != 3 {
                        anyhow::bail!(
                            "Invalid --param {name}={v}: expected 3 colon-separated values (r:g:b), got {}",
                            parts.len()
                        );
                    }
                    (parts[0], parts[1], parts[2])
                } else if let Some(arr) = param_def.default.as_array() {
                    (
                        arr.first().and_then(|v| v.as_f64()).unwrap_or(0.0),
                        arr.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                        arr.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0),
                    )
                } else {
                    log::warn!("Color parameter '{name}' has no usable default; emitting black");
                    (0.0, 0.0, 0.0)
                };
                consts.push_str(&format!("const PARAM_{}_R: f32 = {:.6};\n", upper_name, r));
                consts.push_str(&format!("const PARAM_{}_G: f32 = {:.6};\n", upper_name, g));
                consts.push_str(&format!("const PARAM_{}_B: f32 = {:.6};\n", upper_name, b));
            }
        }
    }

    consts.push('\n');
    Ok(format!("{}{}", consts, shader_src))
}

/// Clamp against the manifest's (previously dead) min/max declarations.
fn manifest_clamp(param_def: &ParamDef, value: f64, name: &str) -> f64 {
    let min = param_def.min.as_ref().and_then(|m| m.as_f64());
    let max = param_def.max.as_ref().and_then(|m| m.as_f64());
    let clamped = if value < min.unwrap_or(f64::MIN) {
        min.unwrap_or(value)
    } else if value > max.unwrap_or(f64::MAX) {
        max.unwrap_or(value)
    } else {
        value
    };
    if clamped != value {
        log::info!(
            "--param {}={} clamped to {} by the manifest min/max",
            name,
            value,
            clamped
        );
    }
    clamped
}

/// Surface manifest keys the schema does not recognize — a typo (`parameter`,
/// `deafults`) used to fall through silently and was invisible for months.
fn warn_unknown_manifest_keys(manifest: &TemplateManifest, template: &str) {
    if !manifest.unknown.is_empty() {
        let keys: Vec<String> = manifest.unknown.keys().cloned().collect();
        log::warn!(
            "Template '{}' manifest has unknown keys (ignored): {}",
            template,
            keys.join(", ")
        );
    }
}

fn validate_wgsl_identifier(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.chars().enumerate().all(|(index, c)| {
            c == '_' || c.is_ascii_alphabetic() || (index > 0 && c.is_ascii_alphanumeric())
        });
    if !valid {
        anyhow::bail!("--param key '{name}' is not a valid WGSL identifier");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::manifest::{ParamDef, ShaderPaths};
    use super::*;

    fn manifest_with(parameters: Vec<(&str, &str, serde_json::Value)>) -> TemplateManifest {
        TemplateManifest {
            name: "test".into(),
            display_name: "Test".into(),
            description: String::new(),
            shaders: ShaderPaths {
                fragment: "main.wgsl".into(),
                compute: None,
            },
            default_effects: vec![],
            fft_history: false,
            scene: false,
            poster_text: false,
            simulation: None,
            palette: None,
            parameters: parameters
                .into_iter()
                .map(|(name, kind, default)| {
                    let param_type = match kind {
                        "int" => ParamType::Int,
                        "float" => ParamType::Float,
                        "bool" => ParamType::Bool,
                        "color" => ParamType::Color,
                        other => panic!("test helper: unknown param kind '{other}'"),
                    };
                    (
                        name.to_string(),
                        ParamDef {
                            param_type,
                            default,
                            min: None,
                            max: None,
                        },
                    )
                })
                .collect(),
            unknown: HashMap::new(),
        }
    }

    fn write_template(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"name":"{name}","display_name":"{name}","shaders":{{"fragment":"main.wgsl"}}}}"#),
        ).unwrap();
        std::fs::write(dir.join("main.wgsl"), "@fragment fn fs_main() {}").unwrap();
    }

    #[test]
    fn explicit_paths_work_without_installation_assets() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path();
        let custom = cwd.join("custom").join("look");
        write_template(&custom, "look");
        for name in [custom.to_str().unwrap(), "custom/look"] {
            let path = resolve_template_dir(name, cwd, &[]).unwrap();
            assert_eq!(path, custom);
            assert_eq!(load_template_dir(&path).unwrap().manifest.name, "look");
        }
    }

    #[test]
    fn discovers_user_templates_and_falls_through_to_installed_assets() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("project");
        let installed = temp.path().join("installed");
        let source = temp.path().join("removed-source-tree");
        write_template(&cwd.join("templates/override"), "user");
        write_template(&installed.join("templates/override"), "installed");
        write_template(&installed.join("templates/only-installed"), "installed");
        let dirs = search_directories("templates", &cwd, Some(&installed.join("sonica")), &source);
        assert_eq!(
            filesystem_template_names(&dirs)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["only-installed", "override"]
        );
        assert_eq!(
            resolve_template_dir("override", &cwd, &dirs).unwrap(),
            cwd.join("templates/override")
        );
        assert_eq!(
            resolve_template_dir("only-installed", &cwd, &dirs).unwrap(),
            installed.join("templates/only-installed")
        );
        write_template(&cwd.join("override"), "explicit");
        assert_eq!(
            resolve_template_dir("override", &cwd, &dirs).unwrap(),
            cwd.join("override")
        );
    }

    #[test]
    fn rejects_compute_templates_before_loading_shader_files() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("manifest.json"),
            r#"{"name":"compute","display_name":"Compute","shaders":{"fragment":"absent.wgsl","compute":"absent-compute.wgsl"}}"#,
        ).unwrap();
        let message = load_template_dir(temp.path()).err().unwrap().to_string();
        assert!(
            message.contains("compute dispatch is not supported"),
            "{message}"
        );
    }

    fn test_shader() -> &'static str {
        "@fragment fn fs_main() {}"
    }

    #[test]
    fn emits_consts_for_overrides() {
        let manifest = manifest_with(vec![("bar_count", "int", serde_json::json!(64))]);
        let overrides: HashMap<String, String> = [("bar_count".to_string(), "128".to_string())]
            .into_iter()
            .collect();

        let src = inject_params(test_shader(), &manifest, &overrides).unwrap();

        assert!(src.contains("const PARAM_BAR_COUNT: i32 = 128;"));
        assert!(src.ends_with(test_shader()));
    }

    #[test]
    fn rejects_unknown_override_keys() {
        let manifest = manifest_with(vec![]);
        let overrides: HashMap<String, String> = [("bark_count".to_string(), "12".to_string())]
            .into_iter()
            .collect();

        let err = inject_params(test_shader(), &manifest, &overrides).unwrap_err();

        assert!(format!("{err:#}").contains("Unknown template parameter 'bark_count'"));
    }

    #[test]
    fn rejects_unparsable_values_instead_of_falling_back() {
        let manifest = manifest_with(vec![
            ("density", "float", serde_json::json!(0.5)),
            ("mirror", "bool", serde_json::json!(true)),
            ("bars", "int", serde_json::json!(8)),
        ]);

        let bad_float: HashMap<String, String> = [("density".to_string(), "thick".to_string())]
            .into_iter()
            .collect();
        assert!(format!(
            "{err:#}",
            err = inject_params(test_shader(), &manifest, &bad_float).unwrap_err()
        )
        .contains("Invalid --param density=thick"));

        let bad_int: HashMap<String, String> = [("bars".to_string(), "12.5".to_string())]
            .into_iter()
            .collect();
        assert!(format!(
            "{err:#}",
            err = inject_params(test_shader(), &manifest, &bad_int).unwrap_err()
        )
        .contains("expected an integer"));

        let bad_bool: HashMap<String, String> = [("mirror".to_string(), "maybe".to_string())]
            .into_iter()
            .collect();
        assert!(format!(
            "{err:#}",
            err = inject_params(test_shader(), &manifest, &bad_bool).unwrap_err()
        )
        .contains("expected true/false"));
    }

    #[test]
    fn clamps_overrides_to_manifest_min_max() {
        let mut manifest = manifest_with(vec![("brightness", "float", serde_json::json!(1.0))]);
        manifest.parameters.get_mut("brightness").unwrap().max = Some(serde_json::json!(2.0));
        let overrides: HashMap<String, String> = [("brightness".to_string(), "9.0".to_string())]
            .into_iter()
            .collect();

        let src = inject_params(test_shader(), &manifest, &overrides).unwrap();

        assert!(src.contains("const PARAM_BRIGHTNESS: f32 = 2.000000"));
    }

    #[test]
    fn rejects_int_overflowing_i32() {
        let manifest = manifest_with(vec![("bars", "int", serde_json::json!(8))]);
        let overrides: HashMap<String, String> = [("bars".to_string(), "99999999999".to_string())]
            .into_iter()
            .collect();

        let err = inject_params(test_shader(), &manifest, &overrides).unwrap_err();

        assert!(format!("{err:#}").contains("outside the i32 range"));
    }

    #[test]
    fn rejects_non_identifier_keys() {
        let manifest = manifest_with(vec![]);
        let overrides: HashMap<String, String> = [("bar count".to_string(), "1".to_string())]
            .into_iter()
            .collect();

        let err = inject_params(test_shader(), &manifest, &overrides).unwrap_err();

        assert!(format!("{err:#}").contains("not a valid WGSL identifier"));
    }

    #[test]
    fn shared_imports_have_a_complete_embedded_fallback() {
        // This resolver is the production fallback and never searches the
        // source checkout, working directory, or executable directory.
        for name in ["common.wgsl", "modern.wgsl"] {
            let imported = preprocess_imports_with(
                &format!("// #import \"{name}\""),
                load_shared_shader_embedded,
            )
            .unwrap();
            let expected = embedded::embedded_shared_shader(name).unwrap();
            assert_eq!(imported, format!("{expected}\n"));
            validate_embedded_wgsl(&imported, name);
        }
        assert!(preprocess_imports_with(
            "// #import \"missing-from-binary.wgsl\"",
            load_shared_shader_embedded,
        )
        .is_err());
    }

    #[test]
    fn modern_embedded_templates_validate_default_and_boundary_overrides() {
        for name in [
            "spectral_relief",
            "living_membrane",
            "refractive_object",
            "kinetic_poster",
            "ink_flow",
            "granular_sculpture",
        ] {
            let (_, template) = embedded::embedded_templates()
                .iter()
                .find(|(candidate, _)| *candidate == name)
                .unwrap_or_else(|| panic!("'{name}' is missing from the binary"));
            let manifest = parse_manifest_json(template.manifest_json);
            validate_shader_support(&manifest).unwrap();
            let shader =
                preprocess_imports_with(template.fragment_wgsl, load_shared_shader_embedded)
                    .unwrap();
            for variant in ["default", "min", "max"] {
                let overrides = manifest
                    .parameters
                    .iter()
                    .map(|(key, parameter)| {
                        let value = match variant {
                            "min" => parameter.min.as_ref(),
                            "max" => parameter.max.as_ref(),
                            _ => Some(&parameter.default),
                        }
                        .unwrap_or_else(|| panic!("'{name}.{key}' lacks a {variant} value"));
                        assert!(
                            value.is_number(),
                            "'{name}.{key}' has a nonnumeric {variant}"
                        );
                        (key.clone(), value.to_string())
                    })
                    .collect();
                let injected = inject_params(&shader, &manifest, &overrides)
                    .unwrap_or_else(|err| panic!("'{name}' {variant} overrides failed: {err:#}"));
                validate_embedded_wgsl(&injected, &format!("{name} ({variant} overrides)"));
            }
        }
    }
}

/// Compiled-time validated: every embedded template's WGSL (and its
/// `#import` composition with the shared shader) must pass full naga
/// validation, matching what runtime backends enforce.
#[test]
fn embedded_template_shaders_pass_strict_wgsl_validation() {
    validate_embedded_wgsl(
        embedded::embedded_shared_shader("common.wgsl").unwrap(),
        "shaders/common.wgsl",
    );

    for (name, template) in embedded::embedded_templates() {
        let manifest: super::manifest::TemplateManifest =
            parse_manifest_json(template.manifest_json);
        let shader = inject_params(
            template.fragment_wgsl,
            &manifest,
            &std::collections::HashMap::new(),
        )
        .unwrap_or_else(|err| panic!("'{name}' parameter injection failed: {err:#}"));
        let composed = preprocess_imports_with(&shader, load_shared_shader_embedded)
            .unwrap_or_else(|err| panic!("'{name}' import processing failed: {err}"));
        validate_embedded_wgsl(&composed, name);
    }
}

/// Parse a template manifest from its embedded JSON.
#[cfg(test)]
fn parse_manifest_json(manifest_json: &str) -> super::manifest::TemplateManifest {
    serde_json::from_str(manifest_json).expect("embedded template manifest JSON parses")
}

#[cfg(test)]
fn validate_embedded_wgsl(shader: &str, name: &str) {
    let module = naga::front::wgsl::parse_str(shader)
        .unwrap_or_else(|err| panic!("'{name}' WGSL parse error: {err}"));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::default(),
    )
    .validate(&module)
    .unwrap_or_else(|err| panic!("'{name}' WGSL validation error: {err}"));
}
