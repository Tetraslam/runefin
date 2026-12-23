mod dmabuf_pool;
mod ffi;
mod player;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune::{
    AppSpec, Color, Cx, El, Key, KeyEvent, NativeSurface, SurfaceFit, TextStyle, Tx, Waker, col, el,
    row, text,
};

use player::{PlayerCmd, PlayerHandle, SpikeConfig, spawn_player};

struct SpikeApp {
    surface: NativeSurface,
    config: SpikeConfig,
    player: Option<PlayerHandle>,
    running: Arc<AtomicBool>,
    bench_secs: Option<f64>,
    test_resize: bool,
}

fn parse_config() -> (SpikeConfig, Option<f64>, bool) {
    let args = rune::extra_args();
    let mut url = String::new();
    let mut width = 1280u32;
    let mut height = 720u32;
    let mut prefer_10bit = false;
    let mut force_sw = false;
    let mut mute = false;
    let mut flip_y = false;
    let mut auth_header = None;
    let mut start_secs = None;
    let mut bench_secs = None;
    let mut test_resize = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--url" if i + 1 < args.len() => {
                url = args[i + 1].clone();
                i += 1;
            }
            "--width" if i + 1 < args.len() => {
                width = args[i + 1].parse().unwrap_or(1280);
                i += 1;
            }
            "--height" if i + 1 < args.len() => {
                height = args[i + 1].parse().unwrap_or(720);
                i += 1;
            }
            "--10bit" => prefer_10bit = true,
            "--sw" => force_sw = true,
            "--mute" => mute = true,
            "--flip-y" => flip_y = true,
            "--auth-header" if i + 1 < args.len() => {
                auth_header = Some(args[i + 1].clone());
                i += 1;
            }
            "--start" if i + 1 < args.len() => {
                start_secs = args[i + 1].parse().ok();
                i += 1;
            }
            "--bench-secs" if i + 1 < args.len() => {
                bench_secs = args[i + 1].parse().ok();
                i += 1;
            }
            "--test-resize" => test_resize = true,
            other if !other.starts_with('-') && url.is_empty() => {
                url = other.to_string();
            }
            _ => {}
        }
        i += 1;
    }

    if std::env::args().any(|a| a == "--snap") {
        mute = true;
    }
    if url.is_empty() {
        url = "/tmp/opencode/spike-test.mkv".into();
    }

    (
        SpikeConfig {
            url,
            size: [width, height],
            prefer_10bit,
            force_sw,
            mute,
            flip_y,
            auth_header,
            start_secs,
        },
        bench_secs,
        test_resize,
    )
}

fn init_state() -> SpikeApp {
    let (config, bench_secs, test_resize) = parse_config();
    SpikeApp {
        surface: NativeSurface::new(),
        config,
        player: None,
        running: Arc::new(AtomicBool::new(true)),
        bench_secs,
        test_resize,
    }
}

fn setup(s: &mut SpikeApp, wake: Waker) {
    s.surface.set_waker(wake.clone());
    let handle = spawn_player(s.surface.clone(), s.config.clone(), s.running.clone());

    if s.test_resize {
        let tx = handle.clone_sender();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            eprintln!("[mpv-dmabuf] triggering live resize -> 1920x1080");
            tx.send(PlayerCmd::Resize([1920, 1080]));
            std::thread::sleep(Duration::from_millis(700));
            eprintln!("[mpv-dmabuf] triggering live resize -> 1280x720");
            tx.send(PlayerCmd::Resize([1280, 720]));
        });
    }

    if let Some(secs) = s.bench_secs {
        let tel = handle.telemetry.clone();
        let surf = s.surface.clone();
        let running = s.running.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(secs));
            if let Ok(t) = tel.lock() {
                eprintln!("\n=== SPIKE BENCHMARK RESULT ===");
                eprintln!("{}", t.summary_line());
                if let Some(ref p) = t.pool {
                    eprintln!(
                        "pool: node={} egl_vendor='{}' gl='{}' ({}) fourcc={} mod=0x{:x} size={}x{} fence={}",
                        p.render_node,
                        p.egl_vendor,
                        p.gl_renderer,
                        p.gl_version,
                        p.fourcc_name,
                        p.modifier,
                        p.size[0],
                        p.size[1],
                        p.native_fence
                    );
                }
                eprintln!("surface.last_error: {:?}", surf.last_error());
                eprintln!("surface.counts: {:?}", surf.counts());
                eprintln!(
                    "submit_to_complete_us: p50={} p95={} (n={})",
                    player::percentile(&t.submit_to_complete_us, 50),
                    player::percentile(&t.submit_to_complete_us, 95),
                    t.submit_to_complete_us.len()
                );
                eprintln!(
                    "gpu_pass_us: p50={} p95={} (n={})",
                    player::percentile(&t.gpu_pass_us, 50),
                    player::percentile(&t.gpu_pass_us, 95),
                    t.gpu_pass_us.len()
                );
                eprintln!("==============================\n");
            }
            running.store(false, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(80));
            std::process::exit(0);
        });
    }

    s.player = Some(handle);
}

fn on_key(s: &mut SpikeApp, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(ref p) = s.player else { return false };
    match ev.key {
        Key::Text(ref c) if c == " " => {
            p.send(PlayerCmd::TogglePause);
            true
        }
        Key::Right => {
            p.send(PlayerCmd::SeekRelative(10.0));
            true
        }
        Key::Left => {
            p.send(PlayerCmd::SeekRelative(-10.0));
            true
        }
        Key::Text(ref c) if c == "r" => {
            p.send(PlayerCmd::Resize([1920, 1080]));
            true
        }
        Key::Text(ref c) if c == "q" => {
            s.running.store(false, Ordering::Relaxed);
            p.send(PlayerCmd::Stop);
            std::process::exit(0);
        }
        _ => false,
    }
}

fn view(s: &SpikeApp, _cx: &mut Cx<SpikeApp>) -> El {
    let summary = s
        .player
        .as_ref()
        .and_then(|p| p.telemetry.lock().ok().map(|t| t.summary_line()))
        .unwrap_or_else(|| "starting…".into());
    let err = s.surface.last_error();

    let hud_style = TextStyle::new(13.0, 500.0);

    let mut hud = col()
        .key("hud")
        .padding(12.0)
        .radius(10.0)
        .fill(Color::srgba_u8(12, 12, 16, 200))
        .gap(4.0)
        .child(text("runefin · libmpv → dmabuf → rune vulkan").font(hud_style).color(Color::WHITE))
        .child(text(summary).font(hud_style).color(Color::srgba_u8(210, 225, 240, 235)));
    if let Some(e) = err {
        hud = hud.child(text(format!("error: {e}")).font(hud_style).color(Color::srgba_u8(255, 110, 110, 255)));
    }

    el().key("root")
        .w_full()
        .h_full()
        .fill(Color::BLACK)
        .on_key(on_key)
        .child(
            el().key("video-layer")
                .w_full()
                .h_full()
                .native_surface(&s.surface, SurfaceFit::Fit),
        )
        .child(
            row()
                .key("hud-layer")
                .absolute(20.0, 620.0)
                .child(hud),
        )
}

fn main() {
    rune::run(AppSpec {
        setup: Some(setup),
        ..AppSpec::new("Runefin DMA-BUF Spike", (1280.0, 720.0), init_state, view)
    });
}
