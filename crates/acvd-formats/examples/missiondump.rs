//! Dumps every VD mission XML into `sheets/missions.csv`-format rows.
//!
//! `cargo run --release -p acvd-formats --example missiondump -- sheets/missions.csv [disc.iso]`

use std::io::Write;

use acvd_formats::mission::MissionDef;
use acvd_formats::vfs::{self, Disc};

fn cell(value: Option<&str>) -> String {
    let value = value.unwrap_or("");
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let out = args
        .next()
        .unwrap_or_else(|| "sheets/missions.csv".to_string());
    let disc_path = args.next().map(std::path::PathBuf::from);
    let root = vfs::repo_root();
    let path = disc_path.unwrap_or_else(|| vfs::default_disc(&root));
    let disc = Disc::open(&path)?;

    let mut binders: Vec<String> = disc
        .files()
        .into_iter()
        .filter(|p| p.starts_with("bind/mission/") && p.ends_with(".bnd"))
        .filter(|p| {
            p.rsplit('/')
                .next()
                .map(|n| n.starts_with("ch"))
                .unwrap_or(false)
        })
        .collect();
    binders.sort();

    let mut csv = String::from(
        "mission,variant,event,env,message,voice_bank,submission,mtd,bgm,se,chr,map,evidence\n",
    );
    let mut missions = 0;
    let mut variants = 0;
    let mut skipped = Vec::new();
    for binder in &binders {
        let stem = binder
            .rsplit('/')
            .next()
            .unwrap_or(binder)
            .trim_end_matches(".bnd");
        let xml = format!("mission/{stem}.xml");
        let def = match MissionDef::read_from_disc(&disc, &xml) {
            Ok(def) => def,
            Err(e) => {
                skipped.push(format!("{binder}: {e}"));
                continue;
            }
        };
        missions += 1;
        for variant in &def.variants {
            variants += 1;
            csv.push_str(&[
                cell(def.id.as_deref().or(Some(stem))),
                cell(Some(&variant.name)),
                cell(variant.event.as_deref()),
                cell(variant.env.as_deref()),
                cell(variant.message.as_deref()),
                cell(variant.voice_bank.as_deref()),
                cell(variant.submission.as_deref()),
                cell(variant.mtd.as_deref()),
                cell(variant.bgm.as_deref()),
                cell(variant.se.as_deref()),
                cell(variant.chr.as_deref()),
                cell(variant.map.as_deref()),
                cell(Some(&format!(
                    "{binder}|{xml} parsed by acvd-formats::mission"
                ))),
            ]
            .join(","));
            csv.push('\n');
        }
    }
    std::fs::write(&out, csv)?;
    eprintln!(
        "missiondump: {missions} missions / {variants} variants from {} binders -> {out}",
        binders.len()
    );
    for line in skipped.iter().take(10) {
        eprintln!("  skipped {line}");
    }
    if skipped.len() > 10 {
        eprintln!("  ... {} more", skipped.len() - 10);
    }
    let _ = std::io::stderr().flush();
    Ok(())
}
