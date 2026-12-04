//! Mission definition XML (`mission/chXXXX.xml` inside `bind/mission/chXXXX.bnd`).
//!
//! The `<AreaList>` root holds one child per mission variant (`<Normal>`, `<actest1>`, ...).
//! Each variant names the `ch_env` MSB, the EVD event script, the mission FMG bank, the map and
//! Chr MSBs, and the audio/material metadata. Path macros are expanded to disc paths:
//!
//! * `$(MapModelData)` -> `model/map`
//! * `$(MissionEventScript)` -> `event/mission`
//! * `$(Common)` -> `` (the disc root)
//!
//! The XML declaration is Shift_JIS; comments in `ch6000.xml` are Japanese.

use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::vfs::Disc;

/// The three path macros named by the ACV/VD mission XMLs.
pub const PATH_MACROS: [(&str, &str); 3] = [
    ("$(MapModelData)", "model/map"),
    ("$(MissionEventScript)", "event/mission"),
    ("$(Common)", ""),
];

/// Expands `$(Name)` macros in a mission XML path.
pub fn expand_path(value: &str) -> String {
    let mut out = value.trim().replace('\\', "/");
    for (name, replacement) in PATH_MACROS {
        out = out.replace(name, replacement);
    }
    out.trim_start_matches('/').to_string()
}

/// One `<Normal>`/`<actestN>` variant of a mission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissionVariant {
    pub name: String,
    pub env: Option<String>,
    pub event: Option<String>,
    pub message: Option<String>,
    pub voice_bank: Option<String>,
    pub submission: Option<String>,
    pub submission_rwd: Option<String>,
    pub mtd: Option<String>,
    pub bgm: Option<String>,
    pub se: Option<String>,
    pub sphere_model: Option<String>,
    pub chr: Option<String>,
    pub map: Option<String>,
    pub nav: Option<String>,
}

impl MissionVariant {
    /// Every disc path this variant names that is expected to ship in the mission binder.
    /// `SubmissionRwd` is omitted: the ACV/VD binders do not ship the `.rwd` reward file.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        [
            self.env.as_deref(),
            self.event.as_deref(),
            self.submission.as_deref(),
            self.mtd.as_deref(),
            self.chr.as_deref(),
            self.map.as_deref(),
            self.nav.as_deref(),
        ]
        .into_iter()
        .flatten()
    }
}

/// A parsed `mission/chXXXX.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissionDef {
    /// The mission id taken from the XML file name (`ch0101`), when known.
    pub id: Option<String>,
    pub variants: Vec<MissionVariant>,
}

impl MissionDef {
    pub fn variant(&self, name: &str) -> Option<&MissionVariant> {
        self.variants.iter().find(|v| v.name == name)
    }

    /// The `Normal` variant, or the first variant when the XML has no `Normal`.
    pub fn default_variant(&self) -> Option<&MissionVariant> {
        self.variant("Normal").or_else(|| self.variants.first())
    }

    /// Fails if any named path is absent from `disc`.
    pub fn validate(&self, disc: &Disc) -> Result<()> {
        for variant in &self.variants {
            for path in variant.paths() {
                if !disc.exists(path) {
                    bail!("{} names missing disc path `{path}`", variant.name);
                }
            }
        }
        Ok(())
    }

    /// Reads `mission/chXXXX.xml` from a disc (the member is indexed through its mission binder).
    pub fn read_from_disc(disc: &Disc, path: &str) -> Result<MissionDef> {
        let bytes = disc
            .read(path)
            .with_context(|| format!("reading mission XML `{path}`"))?;
        let mut def = read(&bytes).with_context(|| format!("parsing `{path}`"))?;
        if def.id.is_none() {
            def.id = mission_id_from_path(path);
        }
        Ok(def)
    }
}

/// Parses a Shift_JIS `AreaList` mission XML.
pub fn read(bytes: &[u8]) -> Result<MissionDef> {
    let (text, _, had_errors) = encoding_rs::SHIFT_JIS.decode(bytes);
    if had_errors {
        bail!("mission XML is not valid Shift_JIS");
    }
    let text = text.trim_start_matches('\u{feff}');
    let doc = roxmltree::Document::parse(text).context("invalid mission XML")?;
    let root = doc.root_element();
    if root.tag_name().name() != "AreaList" {
        bail!("mission XML root is `{}`, expected `AreaList`", root.tag_name().name());
    }

    let mut variants = Vec::new();
    for node in root.children().filter(roxmltree::Node::is_element) {
        let name = node.tag_name().name().to_string();
        let mut variant = MissionVariant {
            name,
            ..Default::default()
        };
        for child in node.children().filter(roxmltree::Node::is_element) {
            match child.tag_name().name() {
                "Area" => {
                    for area in child.children().filter(roxmltree::Node::is_element) {
                        match area.tag_name().name() {
                            "Chr" => variant.chr = child_text(area),
                            "Map" => variant.map = child_text(area),
                            "Nav" => variant.nav = child_text(area),
                            _ => {}
                        }
                    }
                }
                "Env" => variant.env = child_text(child),
                "Event" => variant.event = child_text(child),
                "Message" => variant.message = child_text(child),
                "VoiceBankName" => variant.voice_bank = child_text(child),
                "Submission" => variant.submission = child_text(child),
                "SubmissionRwd" => variant.submission_rwd = child_text(child),
                "Mtd" => variant.mtd = child_text(child),
                "MapBgm" => variant.bgm = child_text(child),
                "MapSe" => variant.se = child_text(child),
                "SphereModel" => variant.sphere_model = child_text(child),
                _ => {}
            }
        }
        variants.push(variant);
    }

    if variants.is_empty() {
        bail!("mission XML has no variants");
    }
    Ok(MissionDef {
        id: None,
        variants,
    })
}

fn child_text(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let text = node.text().unwrap_or_default().trim();
    if text.is_empty() {
        None
    } else {
        Some(expand_path(text))
    }
}

/// `mission/ch0101.xml` -> `ch0101`.
pub fn mission_id_from_path(path: &str) -> Option<String> {
    let stem = Path::new(path).file_stem()?.to_str()?;
    (!stem.is_empty()).then(|| stem.to_string())
}

/// The binder that holds a mission XML: `ch0101` -> `bind/mission/ch0101.bnd`, `0003` ->
/// `bind/mission/mission_0003.bnd`.
pub fn mission_binder_path(id: &str) -> String {
    if id.starts_with("ch") {
        format!("bind/mission/{id}.bnd")
    } else if let Ok(n) = id.parse::<u32>() {
        format!("bind/mission/mission_{n:04}.bnd")
    } else {
        format!("bind/mission/{id}.bnd")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINI: &str = r#"<?xml version="1.0" encoding="Shift_JIS"?>
<AreaList>
  <Normal>
    <Event>$(MissionEventScript)/ch0101.evd</Event>
    <Env>$(MapModelData)/ch_env/m3103_env.msb</Env>
    <Mtd>$(Common)/material/m3103_Mtd.bnd</Mtd>
    <Area><Chr>$(MapModelData)/ch_mission/ch0101_m3103.msb</Chr>
          <Map>$(MapModelData)/m3103/m3103_map.msb</Map></Area>
  </Normal>
  <actest1><Event>$(MissionEventScript)/ch6000_1.evd</Event></actest1>
</AreaList>"#;

    #[test]
    fn expands_mission_path_macros() {
        assert_eq!(
            expand_path("$(MapModelData)/ch_env/m3103_env.msb"),
            "model/map/ch_env/m3103_env.msb"
        );
        assert_eq!(
            expand_path("$(MissionEventScript)/ch0101.evd"),
            "event/mission/ch0101.evd"
        );
        assert_eq!(
            expand_path("$(Common)/material/m3103_Mtd.bnd"),
            "material/m3103_Mtd.bnd"
        );
    }

    #[test]
    fn parses_variants_and_areas() {
        let def = read(MINI.as_bytes()).unwrap();
        assert_eq!(def.variants.len(), 2);
        let normal = def.variant("Normal").unwrap();
        assert_eq!(
            normal.env.as_deref(),
            Some("model/map/ch_env/m3103_env.msb")
        );
        assert_eq!(normal.event.as_deref(), Some("event/mission/ch0101.evd"));
        assert_eq!(
            normal.chr.as_deref(),
            Some("model/map/ch_mission/ch0101_m3103.msb")
        );
        assert_eq!(normal.map.as_deref(), Some("model/map/m3103/m3103_map.msb"));
        assert_eq!(def.variants[1].name, "actest1");
    }

    #[test]
    fn mission_id_and_binder_paths() {
        assert_eq!(
            mission_id_from_path("mission/ch0101.xml").as_deref(),
            Some("ch0101")
        );
        assert_eq!(mission_binder_path("ch0101"), "bind/mission/ch0101.bnd");
        assert_eq!(mission_binder_path("0003"), "bind/mission/mission_0003.bnd");
    }

    #[test]
    fn vd_disc_parses_ch0101_and_ch6000() {
        let Some(disc) = crate::vfs::test_disc() else {
            return;
        };
        let def = MissionDef::read_from_disc(&disc, "mission/ch0101.xml").unwrap();
        assert_eq!(def.id.as_deref(), Some("ch0101"));
        let normal = def.default_variant().unwrap();
        assert_eq!(normal.name, "Normal");
        assert_eq!(normal.env.as_deref(), Some("model/map/ch_env/m3103_env.msb"));
        assert_eq!(normal.event.as_deref(), Some("event/mission/ch0101.evd"));
        assert_eq!(
            normal.chr.as_deref(),
            Some("model/map/ch_mission/ch0101_m3103.msb")
        );
        assert_eq!(normal.map.as_deref(), Some("model/map/m3103/m3103_map.msb"));
        assert_eq!(normal.message.as_deref(), Some("ch0101"));
        assert_eq!(normal.voice_bank.as_deref(), Some("order"));
        assert_eq!(normal.bgm.as_deref(), Some("011"));
        assert_eq!(normal.se.as_deref(), Some("310"));
        def.validate(&disc).unwrap();

        let test = MissionDef::read_from_disc(&disc, "mission/ch6000.xml").unwrap();
        assert_eq!(test.id.as_deref(), Some("ch6000"));
        assert!(test.variants.len() >= 9);
        assert_eq!(
            test.variant("actest2").unwrap().event.as_deref(),
            Some("event/mission/ch6000_2.evd")
        );
    }
}
