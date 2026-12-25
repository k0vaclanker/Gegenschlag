use serde::Serialize;
use std::env;
use std::fs;
use std::path::Path;
use std::time::Instant;

#[derive(Serialize, Clone)]
struct BoxJson {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    score: f32,
    points: Option<[[f32; 2]; 4]>,
}

#[derive(Serialize, Clone)]
struct ResultJson {
    text: String,
    confidence: f32,
    bbox: BoxJson,
}

#[derive(Serialize)]
struct ProcStats {
    peak_rss_kb: Option<u64>,
    threads: Option<u32>,
    cpu_user_s: Option<f64>,
    cpu_sys_s: Option<f64>,
}

fn read_status() -> (Option<u64>, Option<u32>) {
    let mut rss = None;
    let mut threads = None;
    if let Ok(text) = fs::read_to_string("/proc/self/status") {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("VmHWM:") {
                rss = v.split_whitespace().next().and_then(|x| x.parse().ok());
            } else if let Some(v) = line.strip_prefix("Threads:") {
                threads = v.split_whitespace().next().and_then(|x| x.parse().ok());
            }
        }
    }
    (rss, threads)
}

fn read_cpu_ticks() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/self/stat").ok()?;
    let rest = text.rsplit_once(')')?.1.trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime = fields.get(11)?.parse().ok()?;
    let stime = fields.get(12)?.parse().ok()?;
    Some((utime, stime))
}

fn proc_stats() -> ProcStats {
    let (rss, threads) = read_status();
    let (u, s) = read_cpu_ticks()
        .map(|(a, b)| (a as f64 / 100.0, b as f64 / 100.0))
        .unwrap_or((0.0, 0.0));
    ProcStats {
        peak_rss_kb: rss,
        threads,
        cpu_user_s: Some(u),
        cpu_sys_s: Some(s),
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: ocr-probe <det.mnn> <rec.mnn> <charset.txt> <image> [options]\n\
options: --mode engine|stages --threads N --preset normal|fast --min-conf F\n\
         --max-side N --box-thresh F --score-thresh F --warmup N --runs N\n\
         --roi X,Y,W,H --resize W,H --json-out PATH\n\
notes: --roi crops the source frame before OCR; --resize scales the working\n\
       crop to a target full-frame size (e.g. 1920,1080 or 2560,1440); output\n\
       bboxes are reported in target full-frame pixel coordinates (use --width/\n\
       --height with gegenschlag-vision if metadata is not read)."
    );
    std::process::exit(2);
}

fn to_result_json(r: &ocr_rs::OcrResult_, off_x: i32, off_y: i32) -> ResultJson {
    let pts = r
        .bbox
        .points
        .map(|p| [0, 1, 2, 3].map(|k| [p[k].x + off_x as f32, p[k].y + off_y as f32]));
    ResultJson {
        text: r.text.clone(),
        confidence: r.confidence,
        bbox: BoxJson {
            x: r.bbox.rect.left() + off_x,
            y: r.bbox.rect.top() + off_y,
            w: r.bbox.rect.width(),
            h: r.bbox.rect.height(),
            score: r.bbox.score,
            points: pts,
        },
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 5 {
        usage();
    }
    let det_path = &args[1];
    let rec_path = &args[2];
    let charset_path = &args[3];
    let image_path = &args[4];
    let mut mode = "engine".to_string();
    let mut threads: i32 = 4;
    let mut preset = "normal".to_string();
    let mut min_conf: f32 = 0.0;
    let mut max_side: Option<u32> = None;
    let mut box_thresh: Option<f32> = None;
    let mut score_thresh: Option<f32> = None;
    let mut warmup: usize = 1;
    let mut runs: usize = 3;
    let mut json_out: Option<String> = None;
    let mut roi: Option<(u32, u32, u32, u32)> = None;
    let mut resize: Option<(u32, u32)> = None;
    let mut i = 5;
    while i < args.len() {
        let need = |i: usize| -> &str {
            args.get(i + 1).map(|s| s.as_str()).unwrap_or_else(|| {
                eprintln!("missing value for {}", args[i]);
                usage();
            })
        };
        match args[i].as_str() {
            "--mode" => {
                mode = need(i).to_string();
                i += 2;
            }
            "--threads" => {
                threads = need(i).parse().unwrap();
                i += 2;
            }
            "--preset" => {
                preset = need(i).to_string();
                i += 2;
            }
            "--min-conf" => {
                min_conf = need(i).parse().unwrap();
                i += 2;
            }
            "--max-side" => {
                max_side = Some(need(i).parse().unwrap());
                i += 2;
            }
            "--box-thresh" => {
                box_thresh = Some(need(i).parse().unwrap());
                i += 2;
            }
            "--score-thresh" => {
                score_thresh = Some(need(i).parse().unwrap());
                i += 2;
            }
            "--warmup" => {
                warmup = need(i).parse().unwrap();
                i += 2;
            }
            "--runs" => {
                runs = need(i).parse().unwrap();
                i += 2;
            }
            "--roi" => {
                let parts: Vec<&str> = need(i).split(',').collect();
                if parts.len() != 4 {
                    eprintln!("--roi expects X,Y,W,H");
                    usage();
                }
                let nums: Vec<u32> = parts
                    .iter()
                    .map(|p| p.parse::<u32>().unwrap_or_else(|_| {
                        eprintln!("invalid --roi number: {p}");
                        usage();
                    }))
                    .collect();
                roi = Some((nums[0], nums[1], nums[2], nums[3]));
                i += 2;
            }
            "--resize" => {
                let parts: Vec<&str> = need(i).split(',').collect();
                if parts.len() != 2 {
                    eprintln!("--resize expects W,H");
                    usage();
                }
                let nums: Vec<u32> = parts
                    .iter()
                    .map(|p| p.parse::<u32>().unwrap_or_else(|_| {
                        eprintln!("invalid --resize number: {p}");
                        usage();
                    }))
                    .collect();
                resize = Some((nums[0], nums[1]));
                i += 2;
            }
            "--json-out" => {
                json_out = Some(need(i).to_string());
                i += 2;
            }
            "--help" | "-h" => usage(),
            other => {
                eprintln!("unknown option {other}");
                usage();
            }
        }
    }

    let img = match image::open(image_path) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("image open failed: {e}");
            std::process::exit(1);
        }
    };
    let source_w = img.width();
    let source_h = img.height();
    let target_dims = resize.unwrap_or((source_w, source_h));
    if target_dims.0 == 0 || target_dims.1 == 0 {
        eprintln!("--resize dimensions must be positive");
        std::process::exit(2);
    }
    let (frame_w, frame_h) = target_dims;
    let sx = frame_w as f32 / source_w.max(1) as f32;
    let sy = frame_h as f32 / source_h.max(1) as f32;
    let mut img = img;
    let mut off_x = 0i32;
    let mut off_y = 0i32;
    if let Some((rx, ry, rw, rh)) = roi {
        if rw == 0 || rh == 0 || rx.saturating_add(rw) > source_w || ry.saturating_add(rh) > source_h {
            eprintln!(
                "invalid --roi {rx},{ry},{rw},{rh} for source {source_w}x{source_h}"
            );
            std::process::exit(2);
        }
        img = img.crop_imm(rx, ry, rw, rh);
        off_x = (rx as f32 * sx).round() as i32;
        off_y = (ry as f32 * sy).round() as i32;
        if resize.is_some() {
            let crop_w = (rw as f32 * sx).round().max(1.0) as u32;
            let crop_h = (rh as f32 * sy).round().max(1.0) as u32;
            img = img.resize_exact(crop_w, crop_h, image::imageops::FilterType::Triangle);
        }
    } else if resize.is_some() {
        img = img.resize_exact(frame_w, frame_h, image::imageops::FilterType::Triangle);
    }
    let dims = (frame_w, frame_h);
    let input_dims = (img.width(), img.height());
    let stats_before = proc_stats();
    let t0 = Instant::now();

    let mut config = ocr_rs::OcrEngineConfig::new()
        .with_threads(threads)
        .with_min_result_confidence(min_conf);
    if preset == "fast" {
        config = ocr_rs::OcrEngineConfig::fast()
            .with_threads(threads)
            .with_min_result_confidence(min_conf);
    }
    if let Some(ms) = max_side {
        config.det_options = config.det_options.with_max_side_len(ms);
    }
    if let Some(b) = box_thresh {
        config.det_options = config.det_options.with_box_threshold(b);
    }
    if let Some(s) = score_thresh {
        config.det_options = config.det_options.with_score_threshold(s);
    }

    if mode == "engine" {
        let load_start = Instant::now();
        let engine = match ocr_rs::OcrEngine::new(det_path, rec_path, charset_path, Some(config)) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("engine load failed: {e:?}");
                std::process::exit(1);
            }
        };
        let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
        let mut times = Vec::new();
        let mut results: Vec<ResultJson> = Vec::new();
        for n in 0..(warmup + runs) {
            let s = Instant::now();
            let res = match engine.recognize(&img) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("recognize failed run {n}: {e:?}");
                    std::process::exit(1);
                }
            };
            times.push(s.elapsed().as_secs_f64() * 1000.0);
            if n == warmup + runs - 1 || results.is_empty() {
                results.clear();
                results.extend(res.iter().map(|r| to_result_json(r, off_x, off_y)));
            }
        }
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let cold = times.first().copied().unwrap_or(0.0);
        let warm: Vec<f64> = if times.len() > warmup {
            times[warmup..].to_vec()
        } else {
            times.clone()
        };
        let mut sorted = warm.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let warm_median = if sorted.is_empty() {
            0.0
        } else {
            sorted[sorted.len() / 2]
        };
        let warm_min = sorted.first().copied().unwrap_or(0.0);
        let warm_mean = if warm.is_empty() {
            0.0
        } else {
            warm.iter().sum::<f64>() / warm.len() as f64
        };
        let out = serde_json::json!({
            "impl": "ocr-rs-fork-path",
            "version": ocr_rs::version(),
            "mnn_version": ocr_rs::mnn_version(),
            "mode": mode,
            "image": image_path,
            "image_width": dims.0,
            "image_height": dims.1,
            "source_width": source_w,
            "source_height": source_h,
            "input_width": input_dims.0,
            "input_height": input_dims.1,
            "roi": roi.map(|(x, y, w, h)| serde_json::json!({"x": x, "y": y, "w": w, "h": h})),
            "resize": resize.map(|(w, h)| serde_json::json!({"width": w, "height": h})),
            "threads_requested": threads,
            "preset": preset,
            "min_conf": min_conf,
            "max_side_len": max_side,
            "load_ms": load_ms,
            "total_elapsed_ms": total_ms,
            "cold_run_ms": cold,
            "warm_runs_ms": warm,
            "warm_mean_ms": warm_mean,
            "warm_min_ms": warm_min,
            "warm_median_ms": warm_median,
            "all_run_ms": times,
            "result_count": results.len(),
            "results": results,
            "parent_stats_before": stats_before,
            "proc_stats_after": proc_stats(),
        });
        emit(&out, json_out);
    } else if mode == "stages" {
        let inf = ocr_rs::InferenceConfig::new().with_threads(threads).with_precision(
            if preset == "fast" {
                ocr_rs::PrecisionMode::Low
            } else {
                ocr_rs::PrecisionMode::Normal
            },
        );
        let s = Instant::now();
        let det = match ocr_rs::DetModel::from_file(det_path, Some(inf.clone())) {
            Ok(d) => d.with_options(config.det_options.clone()),
            Err(e) => {
                eprintln!("det load failed: {e:?}");
                std::process::exit(1);
            }
        };
        let load_det_ms = s.elapsed().as_secs_f64() * 1000.0;
        let s = Instant::now();
        let rec = match ocr_rs::RecModel::from_file(rec_path, charset_path, Some(inf)) {
            Ok(r) => r.with_options(config.rec_options.clone()),
            Err(e) => {
                eprintln!("rec load failed: {e:?}");
                std::process::exit(1);
            }
        };
        let load_rec_ms = s.elapsed().as_secs_f64() * 1000.0;
        let mut det_times = Vec::new();
        let mut rec_times = Vec::new();
        let mut results: Vec<ResultJson> = Vec::new();
        for _ in 0..(warmup + runs) {
            let s = Instant::now();
            let detections = match det.detect_and_crop(&img) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("detect failed: {e:?}");
                    std::process::exit(1);
                }
            };
            det_times.push(s.elapsed().as_secs_f64() * 1000.0);
            let images: Vec<_> = detections.iter().map(|(img, _)| img.clone()).collect();
            let boxes: Vec<_> = detections.iter().map(|(_, b)| b.clone()).collect();
            let s = Instant::now();
            let rec_results = if images.is_empty() {
                Vec::new()
            } else {
                match rec.recognize_batch(&images) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("rec failed: {e:?}");
                        std::process::exit(1);
                    }
                }
            };
            rec_times.push(s.elapsed().as_secs_f64() * 1000.0);
            results.clear();
            for (r, b) in rec_results.iter().zip(boxes.iter()) {
                if r.confidence < min_conf {
                    continue;
                }
                let pts = b
                    .points
                    .map(|p| [0, 1, 2, 3].map(|k| [p[k].x + off_x as f32, p[k].y + off_y as f32]));
                results.push(ResultJson {
                    text: r.text.clone(),
                    confidence: r.confidence,
                    bbox: BoxJson {
                        x: b.rect.left() + off_x,
                        y: b.rect.top() + off_y,
                        w: b.rect.width(),
                        h: b.rect.height(),
                        score: b.score,
                        points: pts.map(|p| [0, 1, 2, 3].map(|k| [p[k][0], p[k][1]])),
                    },
                });
            }
        }
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let out = serde_json::json!({
            "impl": "ocr-rs-fork-path",
            "version": ocr_rs::version(),
            "mnn_version": ocr_rs::mnn_version(),
            "mode": mode,
            "image": image_path,
            "image_width": dims.0,
            "image_height": dims.1,
            "source_width": source_w,
            "source_height": source_h,
            "input_width": input_dims.0,
            "input_height": input_dims.1,
            "roi": roi.map(|(x, y, w, h)| serde_json::json!({"x": x, "y": y, "w": w, "h": h})),
            "resize": resize.map(|(w, h)| serde_json::json!({"width": w, "height": h})),
            "threads_requested": threads,
            "preset": preset,
            "min_conf": min_conf,
            "max_side_len": max_side,
            "load_det_ms": load_det_ms,
            "load_rec_ms": load_rec_ms,
            "total_elapsed_ms": total_ms,
            "det_runs_ms": det_times,
            "rec_runs_ms": rec_times,
            "result_count": results.len(),
            "results": results,
            "proc_stats_after": proc_stats(),
        });
        emit(&out, json_out);
    } else {
        eprintln!("unsupported mode {mode}");
        std::process::exit(2);
    }
}

fn emit(out: &serde_json::Value, json_out: Option<String>) {
    let text = serde_json::to_string_pretty(out).unwrap();
    if let Some(path) = json_out {
        if let Some(parent) = Path::new(&path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&path, &text).unwrap();
        println!("wrote {path}");
    } else {
        println!("{text}");
    }
}
