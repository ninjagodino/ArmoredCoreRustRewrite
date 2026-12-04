//! Prints bones a `.ani` clip actually moves: `animdiff <disc> <asset path> [asset path ...]`.
//! Bone names come from the binder's `a00_000.ani` skeleton clip. `max_ang` is the largest
//! pairwise local rotation delta in degrees; `max_pos` is the largest pairwise local
//! translation delta in metres. Set `ANIMDIFF_KEYS=1` to dump every key. Static one-key tracks
//! are counted but omitted from the per-bone list.
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let disc = acvd_formats::vfs::Disc::open(std::path::Path::new(&args[0]))?;
    for asset in &args[1..] {
        let (binder, entry) = asset.split_once('|').unwrap_or((asset, ""));
        let prefix = entry.split('_').next().unwrap_or("a00");
        let skel_names: Vec<String> = if entry == format!("{prefix}_000.ani") {
            Vec::new()
        } else {
            let mut names = Vec::new();
            for skel in [format!("{prefix}_000.ani"), "a00_000.ani".to_string()] {
                let skel_path = format!("{binder}|{skel}");
                if let Ok(bytes) = disc.asset(&skel_path) {
                    if let Ok(a) = acvd_formats::ani::read(&bytes) {
                        names = a
                            .bones
                            .iter()
                            .map(|b| {
                                b.rest
                                    .as_ref()
                                    .map_or_else(|| "?".to_string(), |r| r.name.clone())
                            })
                            .collect();
                        break;
                    }
                }
            }
            names
        };
        let anim = acvd_formats::ani::read(&disc.asset(asset)?)?;
        println!(
            "\n=== {asset}  {} frames, {} bones, euler {} ===",
            anim.frames,
            anim.bones.len(),
            anim.euler
        );
        let dump_keys = std::env::var_os("ANIMDIFF_KEYS").is_some();
        let mut moving = 0usize;
        let mut static_tracks = 0usize;
        for (i, b) in anim.bones.iter().enumerate() {
            let keys = &b.track.keys;
            let Some(first) = keys.first() else {
                static_tracks += 1;
                continue;
            };
            let quat = |k: &acvd_formats::ani::Key| {
                if anim.euler {
                    acvd_formats::ani::euler_quat(k.rotation)
                } else {
                    acvd_formats::ani::quat(k.rotation)
                }
            };
            let first_q = quat(first);
            let mut max_ang = 0.0f32;
            let mut max_pos = 0.0f32;
            for k in &keys[1..] {
                let q = quat(k);
                let dot = first_q
                    .iter()
                    .zip(q)
                    .map(|(a, b)| a * b)
                    .sum::<f32>()
                    .abs()
                    .clamp(0.0, 1.0);
                max_ang = max_ang.max(2.0 * dot.acos().to_degrees());
                if let (Some(a), Some(z)) = (k.translation, first.translation) {
                    let d = [a[0][0] - z[0][0], a[0][1] - z[0][1], a[0][2] - z[0][2]];
                    max_pos = max_pos.max((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt());
                }
            }
            if max_ang <= 1.0 && max_pos <= 0.001 {
                static_tracks += 1;
                continue;
            }
            moving += 1;
            let name = b
                .rest
                .as_ref()
                .map(|r| r.name.clone())
                .or_else(|| skel_names.get(i).cloned())
                .unwrap_or_else(|| "?".into());
            println!(
                "{i:3} {:<22} keys {:3} max_ang {:7.2} deg  max_pos {:.4} m",
                name,
                keys.len(),
                max_ang,
                max_pos
            );
            if dump_keys {
                for k in keys {
                    println!(
                        "      f{:3} rot {:?} tr {:?}",
                        k.frame,
                        k.rotation.map(|v| (v * 1000.0).round() / 1000.0),
                        k.translation
                            .map(|t| t[0].map(|v| (v * 1000.0).round() / 1000.0)),
                    );
                }
            }
        }
        println!("moving tracks: {moving}, static/empty tracks: {static_tracks}");
    }
    Ok(())
}
