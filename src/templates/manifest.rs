use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Deserialize)]
pub struct TemplateManifest {
    #[allow(dead_code)]
    pub name: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    pub shaders: ShaderPaths,
    #[serde(default)]
    pub default_effects: Vec<String>,
    /// Opt in to the bounded FFT history texture at group 0, binding 3.
    #[serde(default)]
    pub fft_history: bool,
    /// Opt in to the palette and musical motion uniform at binding 5.
    #[serde(default)]
    pub scene: bool,
    /// Opt in to the title mask texture at binding 4.
    #[serde(default)]
    pub poster_text: bool,
    /// Persistent state at binding 7 and a linear sampler at binding 6.
    #[serde(default)]
    pub simulation: Option<SimulationKind>,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub parameters: HashMap<String, ParamDef>,
    /// Catch-all for keys the schema does not know about. Handwritten
    /// manifests add authoring notes/scratch keys; silently dropping them
    /// hid typos (e.g. `parameter` instead of `parameters`) that rendered
    /// fine but used defaults forever. Loaded templates warn on these.
    #[serde(flatten)]
    pub unknown: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SimulationKind {
    Ink,
}

#[derive(Debug, Deserialize)]
pub struct ShaderPaths {
    pub fragment: String,
    #[serde(default)]
    pub compute: Option<String>,
}

/// Declared parameter data types (manifest `"type"` field).
///
/// An enum (with serde's unknown-variant errors) instead of a bare string, so
/// `{ "type": "floot" }` fails at manifest parse time naming the offending
/// value, rather than skipping through a deep match later.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    Int,
    Float,
    Bool,
    Color,
}

#[derive(Debug, Deserialize)]
pub struct ParamDef {
    #[serde(rename = "type")]
    pub param_type: ParamType,
    pub default: serde_json::Value,
    #[serde(default)]
    pub min: Option<serde_json::Value>,
    #[serde(default)]
    pub max: Option<serde_json::Value>,
}
