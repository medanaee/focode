use clap::{Parser, Subcommand, ValueEnum};
use focode_core::compression::train_shared_dictionary;
use focode_core::config::{
    AspectRatio, EccLevel, EncodeConfig, ModulationKind, PaletteMode, PayloadKind, PhysicalProfile,
};
use focode_core::pipeline::{encode_static, encode_stream};
use focode_core::render::{encode_gif, encode_png};
use focode_core::stress_test::{format_benchmark_table, run_full_stress_suite};
use focode_core::vision::{decode_single_frame, StreamDecoderSession};
use image::codecs::gif::GifDecoder;
use image::AnimationDecoder;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "focode",
    version,
    about = "High-capacity multimodal 2D optical code encoder, decoder, and optical stress-test suite"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum ProfileArg {
    Phone,
    Ultra,
}

impl From<ProfileArg> for PhysicalProfile {
    fn from(p: ProfileArg) -> Self {
        match p {
            ProfileArg::Phone => PhysicalProfile::Phone,
            ProfileArg::Ultra => PhysicalProfile::Ultra,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum EccArg {
    Low,
    Med,
    High,
}

impl From<EccArg> for EccLevel {
    fn from(e: EccArg) -> Self {
        match e {
            EccArg::Low => EccLevel::Low,
            EccArg::Med => EccLevel::Medium,
            EccArg::High => EccLevel::High,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum AspectArg {
    Square,
    Landscape,
    Portrait,
}

impl From<AspectArg> for AspectRatio {
    fn from(a: AspectArg) -> Self {
        match a {
            AspectArg::Square => AspectRatio::Square,
            AspectArg::Landscape => AspectRatio::Landscape,
            AspectArg::Portrait => AspectRatio::Portrait,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Encode a file or JSON config into a static PNG or animated GIF / PNG sequence
    Encode {
        /// Input file path
        #[arg(short, long)]
        input: PathBuf,
        /// Output file path (.png for static, .gif or directory for animated)
        #[arg(short, long)]
        output: PathBuf,
        /// Enable color modulation (defaults to 8 colors unless --colors is set)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        color: bool,
        /// Force monochrome 2-color 1-bit/cell modulation
        #[arg(long = "no-color", conflicts_with = "color")]
        no_color: bool,
        /// Explicit palette color count: 2, 3, 4, 5, 6, or 8 (overrides --color/--no-color)
        #[arg(long)]
        colors: Option<u8>,
        /// Frame aspect ratio: square (1:1), landscape (16:9), or portrait (9:16)
        #[arg(long, value_enum, default_value_t = AspectArg::Square)]
        aspect: AspectArg,
        /// Use Dark Anti-Bloom Spatial Grid (black background + 1px dark gap between colored cells)
        #[arg(long)]
        dark: bool,
        /// Use TriSquare 5-shape modulation (Full Square + 4 rotated diagonal halves x 2/3/4/6/8 colors + Anti-Bloom)
        #[arg(long, conflicts_with = "dark")]
        trisquare: bool,
        /// Enable animated Fountain-coded stream mode
        #[arg(long)]
        animate: bool,
        /// Force static single-frame mode
        #[arg(long = "static", conflicts_with = "animate")]
        static_mode: bool,
        /// Physical scanning profile
        #[arg(long, value_enum, default_value_t = ProfileArg::Phone)]
        profile: ProfileArg,
        /// Reed-Solomon ECC strength (defaults to med for static, low for animated)
        #[arg(long, value_enum)]
        ecc: Option<EccArg>,
        /// Automatically upgrade MONO_STATIC -> COLOR_STATIC if capacity is exceeded
        #[arg(long)]
        auto_upgrade: bool,
        /// Treat input as structured JSON (schema-aware CBOR + crypto string compaction)
        #[arg(long)]
        json: bool,
        /// Optional pre-trained Zstandard dictionary file
        #[arg(long)]
        dict: Option<PathBuf>,
        /// Zstandard compression level (1..=22)
        #[arg(long, default_value_t = 19)]
        level: i32,
        /// Grid size for animated frames (96..=120)
        #[arg(long, default_value_t = 108)]
        grid: u16,
        /// Target FPS for animated GIF export
        #[arg(long, default_value_t = 10)]
        fps: u8,
        /// Number of repair frames to append beyond K source blocks in animated export
        #[arg(long, default_value_t = 12)]
        repair_frames: usize,
        /// Pixel size per module cell
        #[arg(long, default_value_t = 6)]
        cell_px: u32,
    },

    /// Decode a static PNG/JPEG image or an animated GIF / directory of PNG frames
    Decode {
        /// Input image (.png/.jpg/.gif) or directory of frame images
        #[arg(short, long)]
        input: PathBuf,
        /// Output file path for recovered payload
        #[arg(short, long)]
        output: PathBuf,
        /// Optional pre-trained Zstandard dictionary file
        #[arg(long)]
        dict: Option<PathBuf>,
    },

    /// Train a shared Zstandard dictionary from a directory of sample configs
    TrainDict {
        /// Directory containing sample files
        #[arg(short, long)]
        samples_dir: PathBuf,
        /// Output dictionary path
        #[arg(short, long)]
        output: PathBuf,
        /// Maximum dictionary size in bytes
        #[arg(long, default_value_t = 16384)]
        max_size: usize,
    },

    /// Run the full 4-mode Synthetic Optical Stress-Test Harness
    StressTest {
        /// Output JSON benchmark report path (optional)
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Commands::Encode {
            input,
            output,
            color,
            no_color,
            colors,
            aspect,
            dark,
            trisquare,
            animate,
            static_mode,
            profile,
            ecc,
            auto_upgrade,
            json,
            dict,
            level,
            grid,
            fps,
            repair_frames,
            cell_px,
        } => {
            let payload = fs::read(&input).map_err(|e| format!("failed to read input: {e}"))?;
            let dictionary = match dict {
                Some(p) => Some(fs::read(&p).map_err(|e| format!("failed to read dict: {e}"))?),
                None => None,
            };
            let is_color = if no_color { false } else { color };
            let palette = match colors {
                Some(c) => Some(
                    PaletteMode::from_count(c)
                        .ok_or_else(|| format!("invalid --colors {c}; expected 2, 3, 4, 5, 6, or 8"))?,
                ),
                None => None,
            };
            let is_animated = if static_mode { false } else { animate };
            let kind = if json || input.extension().and_then(|s| s.to_str()) == Some("json") {
                PayloadKind::StructuredJson
            } else {
                PayloadKind::RawBytes
            };

            let cfg = EncodeConfig {
                color: is_color,
                palette,
                custom_palette: None,
                aspect: aspect.into(),
                modulation: if trisquare {
                    ModulationKind::TriSquare
                } else if dark {
                    ModulationKind::SpatialDark
                } else {
                    ModulationKind::Spatial
                },
                animation: is_animated,
                profile: profile.into(),
                ecc: ecc.map(Into::into),
                auto_upgrade,
                payload_kind: kind,
                compression_level: level,
                dictionary,
                animated_grid_size: grid,
                fps,
                cell_px,
            };

            if !is_animated {
                let res = encode_static(&payload, &cfg).map_err(|e| e.to_string())?;
                let png = encode_png(&res.image).map_err(|e| e.to_string())?;
                fs::write(&output, png).map_err(|e| format!("failed to write output: {e}"))?;
                println!(
                    "Encoded {} ({}x{} grid, {} -> {} B compressed, ECC={}) to {}",
                    res.mode,
                    res.grid_size,
                    res.grid_size,
                    res.raw_input_bytes,
                    res.compressed_bytes,
                    res.ecc_level,
                    output.display()
                );
            } else {
                let enc = encode_stream(&payload, &cfg).map_err(|e| e.to_string())?;
                let total_frames = enc.source_blocks_k() as usize + repair_frames;
                let mut frames = Vec::with_capacity(total_frames);
                for id in 0..total_frames {
                    frames.push(enc.render_droplet(id as u16).map_err(|e| e.to_string())?);
                }

                if output.extension().and_then(|s| s.to_str()) == Some("gif") {
                    let gif = encode_gif(&frames, fps).map_err(|e| e.to_string())?;
                    fs::write(&output, gif).map_err(|e| format!("failed to write GIF: {e}"))?;
                } else {
                    fs::create_dir_all(&output)
                        .map_err(|e| format!("failed to create output dir: {e}"))?;
                    for (i, f) in frames.iter().enumerate() {
                        let png = encode_png(f).map_err(|e| e.to_string())?;
                        fs::write(output.join(format!("frame_{i:04}.png")), png)
                            .map_err(|e| format!("failed to write frame {i}: {e}"))?;
                    }
                }
                println!(
                    "Encoded {} ({}x{} grid, K={} source blocks + {} repair = {} frames @ {} FPS, {} -> {} B) to {}",
                    enc.mode(),
                    enc.grid_size(),
                    enc.grid_size(),
                    enc.source_blocks_k(),
                    repair_frames,
                    total_frames,
                    fps,
                    enc.raw_input_bytes(),
                    enc.compressed_bytes(),
                    output.display()
                );
            }
            Ok(())
        }

        Commands::Decode {
            input,
            output,
            dict,
        } => {
            let dictionary = match dict {
                Some(p) => Some(fs::read(&p).map_err(|e| format!("failed to read dict: {e}"))?),
                None => None,
            };

            if input.is_dir() {
                let mut paths: Vec<PathBuf> = fs::read_dir(&input)
                    .map_err(|e| format!("read_dir failed: {e}"))?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.is_file())
                    .collect();
                paths.sort();

                let mut session = StreamDecoderSession::new(dictionary);
                for p in paths {
                    let img = image::open(&p)
                        .map_err(|e| format!("failed to open {}: {e}", p.display()))?
                        .to_rgb8();
                    let prog = session.push_frame(&img);
                    if prog.completed {
                        break;
                    }
                }
                let data = session
                    .try_finish()
                    .ok_or_else(|| "incomplete stream: not enough valid frames".to_owned())?;
                fs::write(&output, &data).map_err(|e| format!("failed to write output: {e}"))?;
                println!(
                    "Decoded animated sequence ({} bytes, BLAKE3={}) to {}",
                    data.len(),
                    blake3::hash(&data).to_hex(),
                    output.display()
                );
            } else if input.extension().and_then(|s| s.to_str()) == Some("gif") {
                let raw = fs::read(&input).map_err(|e| format!("failed to read GIF: {e}"))?;
                let decoder =
                    GifDecoder::new(Cursor::new(raw)).map_err(|e| format!("GIF decode: {e}"))?;
                let frames = decoder
                    .into_frames()
                    .collect_frames()
                    .map_err(|e| format!("GIF frames: {e}"))?;

                let mut session = StreamDecoderSession::new(dictionary);
                for frame in frames {
                    let rgba = frame.into_buffer();
                    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
                    let prog = session.push_frame(&rgb);
                    if prog.completed {
                        break;
                    }
                }
                let data = session
                    .try_finish()
                    .ok_or_else(|| "incomplete GIF stream: not enough valid frames".to_owned())?;
                fs::write(&output, &data).map_err(|e| format!("failed to write output: {e}"))?;
                println!(
                    "Decoded animated GIF ({} bytes, BLAKE3={}) to {}",
                    data.len(),
                    blake3::hash(&data).to_hex(),
                    output.display()
                );
            } else {
                let img = image::open(&input)
                    .map_err(|e| format!("failed to open image: {e}"))?
                    .to_rgb8();
                let res = decode_single_frame(&img, dictionary.as_deref())
                    .map_err(|e| e.to_string())?;
                fs::write(&output, &res.payload)
                    .map_err(|e| format!("failed to write output: {e}"))?;
                println!(
                    "Decoded {} ({}x{}, {} bytes, RS_corr={}, erasures={}, BLAKE3={}) to {}",
                    res.metrics.mode,
                    res.metrics.grid_size,
                    res.metrics.grid_size,
                    res.payload.len(),
                    res.metrics.rs_symbols_corrected,
                    res.metrics.erasures_used,
                    blake3::hash(&res.payload).to_hex(),
                    output.display()
                );
            }
            Ok(())
        }

        Commands::TrainDict {
            samples_dir,
            output,
            max_size,
        } => {
            let mut samples = Vec::new();
            for entry in fs::read_dir(&samples_dir)
                .map_err(|e| format!("failed to read samples_dir: {e}"))?
            {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.is_file() {
                    samples.push(fs::read(&path).map_err(|e| e.to_string())?);
                }
            }
            let dict = train_shared_dictionary(&samples, max_size).map_err(|e| e.to_string())?;
            fs::write(&output, &dict).map_err(|e| format!("failed to write dict: {e}"))?;
            println!(
                "Trained shared Zstd dictionary ({} bytes from {} samples) -> {}",
                dict.len(),
                samples.len(),
                output.display()
            );
            Ok(())
        }

        Commands::StressTest { json_out } => {
            println!("Running Synthetic Optical Stress-Test Harness across all 4 operating modes...\n");
            let rows = run_full_stress_suite();
            println!("{}", format_benchmark_table(&rows));
            if let Some(path) = json_out {
                let json = serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?;
                fs::write(&path, json).map_err(|e| format!("failed to write JSON report: {e}"))?;
            }
            let all_passed = rows.iter().all(|r| r.passed);
            if !all_passed {
                return Err("one or more optical stress-test cases failed".into());
            }
            println!("ALL {} OPTICAL STRESS-TEST CASES PASSED 100%!", rows.len());
            Ok(())
        }
    }
}
