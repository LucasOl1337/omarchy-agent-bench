use crate::config::{BenchConfig, LayoutMode, Paths, normalize_name, parse_legacy_workspaces, resolve_layout, validate_name};
use crate::cua::guard::{filter_cua_catalog, guard_cua_request, normalize_cua_request};
use crate::hypr::{HyprEvent, parse_event_line};
use crate::profiles::{ProfileCatalog, gc_sessions, provide_bench_profile};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

fn temp_paths(tag: &str) -> (PathBuf, Paths) {
    let root = std::env::temp_dir().join(format!(
        "agent-bench-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = fs::create_dir_all(&root);
    let paths = Paths {
        home: root.clone(),
        config_dir: root.join("config/agent-bench"),
        state_dir: root.join("state/agent-bench"),
        runtime_dir: root.join("runtime/agent-bench"),
        sessions_dir: root.join("sessions"),
        openbox_xml: root.join("config/agent-bench/openbox.xml"),
        hypr_lua: root.join("config/hypr/agent-bench.lua"),
    };
    (root, paths)
}

#[test]
fn station_8_maps_to_three_monitors_and_picks_ultrawide_for_cofre() {
    let (root, paths) = temp_paths("station8");
    let cfg = BenchConfig {
        station: Some(8),
        ..Default::default()
    };
    let monitors = vec![
        ("HDMI-A-1".into(), 1920, 1080, "Samsung LS27".into()),
        ("DP-1".into(), 2560, 1440, "ASUS VG32VQ1B".into()),
        ("DP-3".into(), 3440, 1440, "ASUS VG34WQML5A".into()),
    ];
    let layout = resolve_layout(&paths, &cfg, &monitors);
    assert_eq!(layout.mode, LayoutMode::Station);
    assert_eq!(layout.station, Some(8));
    assert_eq!(layout.workspaces, vec![22, 23, 24]);
    // Ultrawide 3440x1440 (DP-3) is the 3rd output -> workspace 24!
    assert_eq!(layout.vault_workspace, 24);
    assert_eq!(layout.workspace_monitors.get(&24).map(String::as_str), Some("DP-3"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_workspaces_file_resolves_monitor_block_without_leaking_host_config() {
    let ws = parse_legacy_workspaces(
        "6-10 monitor=Lenovo Group Limited",
        "0\t\tLG\n2\teDP-1\tLenovo Group Limited LEN153WUXGA\n",
    );
    assert_eq!(ws, Some(vec![26, 27, 28, 29, 30]));
}

#[test]
fn normalize_name_handles_accents_spaces_and_uppercase() {
    assert_eq!(normalize_name("Cofre Canal YT Épico!").unwrap(), "cofre-canal-yt-epico");
    assert_eq!(normalize_name("Prospecção_2026").unwrap(), "prospeccao-2026");
    assert!(validate_name("cofre").is_ok());
    assert!(validate_name("../evil").is_err());
    assert!(validate_name("UPPER").is_err());
}

#[test]
fn reusable_profile_catalog_registers_searches_and_protects_from_gc() {
    let (root, paths) = temp_paths("profiles");
    let mut cat = ProfileCatalog::load(&paths);
    assert!(cat.is_persistent("cofre"));

    let entry = cat
        .register(
            &paths,
            "cofre-yt-dark",
            "YouTube Studio canal dark + Gmail do canal",
            vec!["youtube".into(), "dark".into()],
        )
        .unwrap();
    assert_eq!(entry.name, "cofre-yt-dark");
    assert!(paths.bench_state("cofre-yt-dark").join(".keep").exists());

    // Reload from disk and search by tag/description
    let reloaded = ProfileCatalog::load(&paths);
    let hits = reloaded.search(Some("youtube"));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "cofre-yt-dark");

    // Disposable bench gets `.efemero`, persistent does not
    let disp = provide_bench_profile(&paths, "teste-efemero").unwrap();
    assert!(disp.join(".efemero").exists());
    let pers = provide_bench_profile(&paths, "cofre-yt-dark").unwrap();
    assert!(!pers.join(".efemero").exists());

    // GC with days=0 must keep `cofre-yt-dark` and remove `teste-efemero`
    let report = gc_sessions(&paths, 0, true, false);
    assert!(report.kept.iter().any(|k| k.name == "cofre-yt-dark"));
    assert!(report.removed.iter().any(|r| r.name == "teste-efemero"));
    assert!(!paths.bench_state("teste-efemero").exists());
    assert!(paths.bench_state("cofre-yt-dark").exists());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn hyprland_event_parser_decodes_socket2_events() {
    match parse_event_line("workspacev2>>24,24") {
        HyprEvent::Workspace { id, name } => {
            assert_eq!(id, 24);
            assert_eq!(name, "24");
        }
        other => panic!("unexpected: {other:?}"),
    }
    match parse_event_line("activewindowv2>>55a1bc20") {
        HyprEvent::ActiveWindowV2 { address } => assert_eq!(address, "0x55a1bc20"),
        other => panic!("unexpected: {other:?}"),
    }
    match parse_event_line("movewindowv2>>55a1bc20,22,22") {
        HyprEvent::MoveWindowV2 { address, workspace_id } => {
            assert_eq!(address, "0x55a1bc20");
            assert_eq!(workspace_id, 22);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn cua_guards_default_foreground_and_block_unsafe_tools() {
    let (root, paths) = temp_paths("cua");
    let req = normalize_cua_request(json!({
        "method": "tools/call",
        "params": { "name": "click", "arguments": { "x": 100, "y": 200 } }
    }));
    assert_eq!(req.pointer("/params/arguments/delivery_mode").and_then(|v| v.as_str()), Some("foreground"));

    let catalog = filter_cua_catalog(vec![
        json!({ "name": "click", "inputSchema": { "type": "object", "properties": { "delivery_mode": { "type": "string" } } } }),
        json!({ "name": "launch_app", "inputSchema": { "type": "object" } }),
        json!({ "name": "set_config", "inputSchema": { "type": "object" } }),
        json!({ "name": "browser_click", "inputSchema": { "type": "object" } }),
    ]);
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0]["name"], "click");
    assert_eq!(catalog[0].pointer("/inputSchema/properties/delivery_mode/default").and_then(|v| v.as_str()), Some("foreground"));

    for blocked in ["launch_app", "set_config", "install_extension", "browser_navigate", "replay_trajectory", "get_accessibility_tree"] {
        let res = guard_cua_request(&paths, "cofre", &json!({
            "method": "tools/call",
            "params": { "name": blocked, "arguments": {} }
        }));
        assert!(res.is_err(), "{blocked} must be refused");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn seccomp_uinput_guard_blocks_ui_dev_create_in_child() {
    // Run inside a forked child so the test runner process itself does not inherit the filter.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        let code = match crate::cua::guard::install_uinput_seccomp_filter() {
            Ok(()) => 0,
            Err(_) => 1,
        };
        unsafe { libc::_exit(code) };
    } else {
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }
}

#[test]
fn http_local_get_json_reads_http11_keep_alive_immediately() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        use std::io::BufRead;
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(sock.try_clone().unwrap());
        let mut first_line = String::new();
        reader.read_line(&mut first_line).unwrap();
        assert_eq!(first_line, "GET /json/version HTTP/1.1\r\n");
        let body = r#"{"Browser":"Chrome/158.0","webSocketDebuggerUrl":"ws://127.0.0.1:19082/devtools/browser/abc"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        sock.write_all(resp.as_bytes()).unwrap();
        sock.flush().unwrap();
        // Deliberately keep socket open to prove client does not block waiting for EOF
        std::thread::sleep(Duration::from_millis(800));
    });

    let start = Instant::now();
    let val = crate::bench::http_local_get_json(port, "/json/version", "GET").unwrap();
    let elapsed = start.elapsed();
    assert_eq!(val["Browser"], "Chrome/158.0");
    assert!(elapsed < Duration::from_millis(400), "hung waiting for keep-alive: {elapsed:?}");
    let _ = srv.join();
}

#[test]
fn fila_allows_first_slot_on_low_vram_laptop_and_gates_second_slot() {
    use crate::fila::{FilaState, Vaga, capacity_block_with_vram};

    let cfg = BenchConfig::default();
    let empty = FilaState::default();
    // 1st slot MUST enter even on a laptop iGPU with 1511 MiB free VRAM
    assert!(capacity_block_with_vram(&empty, &cfg, 1000.0, Some(1511)).is_none());

    // 2nd slot MUST block with vram_insuficiente when free VRAM < 9000 MiB
    let one_busy = FilaState {
        vagas: vec![Vaga {
            bench: "job1".into(),
            motivo: "render".into(),
            desde: 100.0,
            renovado: 950.0,
            automatico: false,
        }],
        espera: vec![],
    };
    let blk = capacity_block_with_vram(&one_busy, &cfg, 1000.0, Some(1511)).unwrap();
    assert_eq!(blk.codigo, "vram_insuficiente");
    // 2nd slot allowed once free VRAM >= 9000 MiB and warmup elapsed
    assert!(capacity_block_with_vram(&one_busy, &cfg, 1000.0, Some(10500)).is_none());
}

#[test]
fn fill_secret_validates_exact_origin_and_blocks_http_or_spoof() {
    use crate::web::validate_secret_origin;

    assert_eq!(
        validate_secret_origin("https://memed.com.br/accounts/sign-in", "memed.com.br").unwrap(),
        "memed.com.br"
    );
    assert_eq!(
        validate_secret_origin("https://memed.com.br/accounts/sign-in", "https://memed.com.br").unwrap(),
        "memed.com.br"
    );
    assert_eq!(
        validate_secret_origin("http://127.0.0.1:8080/login", "127.0.0.1").unwrap(),
        "127.0.0.1"
    );
    // Reject plain HTTP for remote domains
    assert!(
        validate_secret_origin("http://memed.com.br/login", "memed.com.br")
            .unwrap_err()
            .to_string()
            .contains("origin_insecure")
    );
    assert!(validate_secret_origin("https://memed.com.br/login", "http://memed.com.br").is_err());
    // Reject spoofed prefix/subdomain or mismatched host with origin_mismatch
    assert!(
        validate_secret_origin("http://127.0.0.1:8080/login", "https://evil.com")
            .unwrap_err()
            .to_string()
            .contains("origin_mismatch")
    );
    assert!(validate_secret_origin("https://memed.com.br.evil.com/login", "memed.com.br").is_err());
    assert!(validate_secret_origin("https://evil.com/memed.com.br", "memed.com.br").is_err());
}

#[test]
fn standby_page_generates_dark_file_url_and_idle_url_classifier() {
    let (root, paths) = temp_paths("standby");
    let url = crate::bench::ensure_standby_page(&paths, "cofre").unwrap();
    assert!(url.starts_with("file://") && url.ends_with("/standby.html"));
    let html = fs::read_to_string(paths.bench_state("cofre").join("standby.html")).unwrap();
    assert!(html.contains("Bancada · cofre"));
    assert!(html.contains("#0d1522"));

    assert!(crate::bench::is_idle_url(&url));
    assert!(crate::bench::is_idle_url("about:blank"));
    assert!(crate::bench::is_idle_url("chrome://newtab/"));
    assert!(!crate::bench::is_idle_url("https://help.lojasync.napassarela.com/"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn clamp_viewport_fits_ultrawide_and_guards_minimum() {
    use crate::config::{clamp_viewport, parse_geometry};

    assert_eq!(clamp_viewport(2732, 1110), (2732, 1110));
    assert_eq!(clamp_viewport(2028, 1110), (2028, 1110));
    assert_eq!(clamp_viewport(1516, 822), (1516, 822));
    // Odd dimensions rounded down to even
    assert_eq!(clamp_viewport(2731, 1109), (2730, 1108));
    // Too-small split clamped to safe floor so sites never break
    assert_eq!(clamp_viewport(700, 500), (960, 640));
    assert_eq!(parse_geometry("2732x1110"), Some((2732, 1110)));
    assert_eq!(parse_geometry("invalid"), None);
}

#[test]
fn compute_tile_rects_non_overlapping_for_1_2_3_4_missions() {
    use crate::web::{TileRect, compute_tile_rects};

    fn overlaps(a: TileRect, b: TileRect) -> bool {
        a.left < b.left + b.width
            && a.left + a.width > b.left
            && a.top < b.top + b.height
            && a.top + a.height > b.top
    }

    // 1 mission fills full ultrawide
    let r1 = compute_tile_rects(2732, 1110, 1);
    assert_eq!(r1.len(), 1);
    assert_eq!((r1[0].left, r1[0].top, r1[0].width, r1[0].height), (0, 0, 2732, 1110));

    // 2 missions split 50/50 side-by-side on ultrawide with zero overlap
    let r2 = compute_tile_rects(2732, 1110, 2);
    assert_eq!(r2.len(), 2);
    assert!(!overlaps(r2[0], r2[1]));
    assert_eq!(r2[0].height, 1110);
    assert_eq!(r2[1].height, 1110);
    assert!(r2[0].width >= 1360 && r2[1].width >= 1360);

    // 3 missions on ultrawide -> 3 side-by-side full-height columns
    let r3_ultra = compute_tile_rects(2732, 1110, 3);
    assert_eq!(r3_ultra.len(), 3);
    assert!(r3_ultra.iter().all(|r| r.height == 1110));
    for i in 0..3 {
        for j in (i + 1)..3 {
            assert!(!overlaps(r3_ultra[i], r3_ultra[j]));
        }
    }

    // 3 missions on 16:9 laptop -> 2 top + 1 full-width bottom
    let r3_fhd = compute_tile_rects(1516, 822, 3);
    assert_eq!(r3_fhd.len(), 3);
    assert_eq!(r3_fhd[2].width, 1516);
    for i in 0..3 {
        for j in (i + 1)..3 {
            assert!(!overlaps(r3_fhd[i], r3_fhd[j]));
        }
    }

    // 4 missions -> 2x2 grid with zero overlap
    let r4 = compute_tile_rects(2732, 1110, 4);
    assert_eq!(r4.len(), 4);
    for i in 0..4 {
        for j in (i + 1)..4 {
            assert!(!overlaps(r4[i], r4[j]));
        }
    }
}

#[test]
fn station_9_takes_precedence_over_legacy_workspaces_file_and_honors_bench_overrides() {
    use crate::config::resolve_layout_for_bench;
    use std::collections::BTreeMap;

    let (root, paths) = temp_paths("station9-override");
    fs::create_dir_all(&paths.config_dir).unwrap();
    // Even if a stale legacy `~/.config/agent-bench/workspaces` exists with `26-30`,
    // explicit `station = 9` in config.toml MUST win so Station 9 owns [25, 26, 27].
    fs::write(paths.config_dir.join("workspaces"), "26-30\n").unwrap();

    let mut bench_stations = BTreeMap::new();
    bench_stations.insert("dailywork-campanhas".into(), 7);
    let cfg = BenchConfig {
        station: Some(9),
        bench_stations,
        ..Default::default()
    };
    let monitors = vec![
        ("HDMI-A-1".into(), 1920, 1080, "Samsung LS27".into()),
        ("DP-1".into(), 2560, 1440, "ASUS VG32VQ1B".into()),
        ("DP-3".into(), 3440, 1440, "ASUS VG34WQML5A".into()),
    ];

    let default_layout = resolve_layout(&paths, &cfg, &monitors);
    assert_eq!(default_layout.mode, LayoutMode::Station);
    assert_eq!(default_layout.station, Some(9));
    assert_eq!(default_layout.workspaces, vec![25, 26, 27]);
    assert_eq!(default_layout.vault_workspace, 27);

    // Regular bench stays on Station 9
    let cofre_layout = resolve_layout_for_bench(&paths, &cfg, "cofre", &default_layout, &monitors);
    assert_eq!(cofre_layout.station, Some(9));
    assert_eq!(cofre_layout.workspaces, vec![25, 26, 27]);

    // DailyWork override routes `dailywork-campanhas` to Station 7 [19, 20, 21]
    let dw_layout = resolve_layout_for_bench(
        &paths,
        &cfg,
        "dailywork-campanhas",
        &default_layout,
        &monitors,
    );
    assert_eq!(dw_layout.station, Some(7));
    assert_eq!(dw_layout.workspaces, vec![19, 20, 21]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn area_proportional_distribution_fills_empty_monitors_then_balances_by_screen_area() {
    use crate::views::{choose_station_workspace, ideal_station_counts};
    use std::collections::BTreeMap;

    let (root, paths) = temp_paths("station9-balance");
    let cfg = BenchConfig {
        station: Some(9),
        ..Default::default()
    };
    let monitors = vec![
        ("HDMI-A-1".into(), 1920, 1080, "Samsung LS27".into()),
        ("DP-1".into(), 2560, 1440, "ASUS VG32VQ1B".into()),
        ("DP-3".into(), 3440, 1440, "ASUS VG34WQML5A".into()),
    ];
    let layout = resolve_layout(&paths, &cfg, &monitors);
    // Logical areas at scale 1.25: HDMI-A-1 (25)=1536x864, DP-1 (26)=2048x1152, DP-3 (27)=2752x1152
    let mut areas = BTreeMap::new();
    areas.insert(25, 1536 * 864);
    areas.insert(26, 2048 * 1152);
    areas.insert(27, 2752 * 1152);
    let empty_base = BTreeMap::new();

    // 3 benches -> 1 on each monitor (no idle screen!)
    let b3: Vec<String> = vec!["cofre", "a", "b"].into_iter().map(String::from).collect();
    let c3 = ideal_station_counts(&b3, &layout, &areas, &empty_base);
    assert_eq!((c3[&25], c3[&26], c3[&27]), (1, 1, 1));

    // 6 benches -> ultrawide DP-3 gets 3, QHD DP-1 gets 2, FHD HDMI-A-1 gets 1
    let b6: Vec<String> = vec!["cofre", "a", "b", "c", "d", "e"]
        .into_iter()
        .map(String::from)
        .collect();
    let c6 = ideal_station_counts(&b6, &layout, &areas, &empty_base);
    assert_eq!((c6[&25], c6[&26], c6[&27]), (1, 2, 3));

    // 8 benches -> 2 on HDMI-A-1, 3 on DP-1, 3 on DP-3 (avoids 1/8 dwindle spiral cramping!)
    let b8: Vec<String> = vec!["cofre", "a", "b", "c", "d", "e", "f", "g"]
        .into_iter()
        .map(String::from)
        .collect();
    let c8 = ideal_station_counts(&b8, &layout, &areas, &empty_base);
    assert_eq!((c8[&25], c8[&26], c8[&27]), (2, 3, 3));

    // Station 7 with DailyWork app already occupying ws 21 (DP-3):
    // `dailywork-campanhas` should pick the largest EMPTY monitor -> DP-1 (ws 20)!
    let s7 = crate::config::resolve_station_layout(&paths, 7, None, &monitors);
    let mut s7_areas = BTreeMap::new();
    s7_areas.insert(19, 1536 * 864);
    s7_areas.insert(20, 2048 * 1152);
    s7_areas.insert(21, 2752 * 1152);
    let mut s7_base = BTreeMap::new();
    s7_base.insert(21, 1); // DailyWork app on DP-3
    let c_dw = ideal_station_counts(&["dailywork-campanhas".into()], &s7, &s7_areas, &s7_base);
    assert_eq!((c_dw[&19], c_dw[&20], c_dw[&21]), (0, 1, 0));

    // `[station_monitors] 7 = ["DP-1", "HDMI-A-1"]`: only the side monitors, packed on DP-1 first.
    let mut cfg = crate::config::BenchConfig::default();
    cfg.station_monitors.insert(
        "7".into(),
        vec!["DP-1".into(), "HDMI-A-1".into(), "NOPE-9".into()],
    );
    let s7p = crate::config::apply_station_monitors(&cfg, s7.clone());
    assert!(s7p.packed);
    assert_eq!(s7p.workspaces, vec![20, 19]);
    assert!(!s7p.contains(21));
    // Terminals on both side monitors: the bench still lands on DP-1 (roomiest preferred tile).
    let mut busy = BTreeMap::new();
    busy.insert(19, 2);
    busy.insert(20, 2);
    busy.insert(21, 1);
    assert_eq!(choose_station_workspace("dailywork-campanhas", &s7p, &s7_areas, &busy), 20);
    // Three benches fit on DP-1 together; the fourth spills to HDMI-A-1, never to DP-3.
    let four: Vec<String> = ["dailywork-a", "dailywork-b", "dailywork-c", "dailywork-d"]
        .into_iter()
        .map(String::from)
        .collect();
    let c4 = ideal_station_counts(&four[..2], &s7p, &s7_areas, &BTreeMap::new());
    assert_eq!((c4.get(&19).copied().unwrap_or(0), c4[&20]), (0, 2));
    let c4 = ideal_station_counts(&four, &s7p, &s7_areas, &BTreeMap::new());
    assert_eq!(c4.get(&21), None);
    assert_eq!(c4[&20] + c4[&19], 4);
    assert!(c4[&20] >= 2);
    // A Station without preference keeps the balanced layout.
    let s9 = crate::config::apply_station_monitors(&cfg, layout.clone());
    assert!(!s9.packed);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn viewer_target_viewport_scales_xwayland_physical_pixels_under_force_zero_scaling() {
    use crate::config::viewer_target_viewport;

    // XWayland Vncviewer on 1.25x monitor with force_zero_scaling=true -> physical pixels!
    assert_eq!(viewer_target_viewport(2732, 1110, 1.25, true, true), (3414, 1388));
    assert_eq!(viewer_target_viewport(1011, 1110, 1.25, true, true), (1264, 1388));
    assert_eq!(viewer_target_viewport(1516, 822, 1.25, true, true), (1894, 1028));
    // Native Wayland or force_zero_scaling=false -> logical pixels unchanged
    assert_eq!(viewer_target_viewport(1516, 822, 1.25, false, true), (1516, 822));
    assert_eq!(viewer_target_viewport(1516, 822, 1.25, true, false), (1516, 822));
}

#[test]
fn config_toml_parses_station_monitors_and_always_open() {
    let cfg: BenchConfig = toml::from_str(
        r#"
station = 9
always_open = ["dailywork-campanhas"]

[bench_stations]
dailywork-campanhas = 7

[station_monitors]
7 = ["HDMI-A-1"]
"#,
    )
    .expect("config.toml válido");
    assert_eq!(cfg.station, Some(9));
    assert_eq!(cfg.bench_stations["dailywork-campanhas"], 7);
    assert_eq!(cfg.station_monitors["7"], vec!["HDMI-A-1".to_string()]);
    assert_eq!(cfg.always_open, vec!["dailywork-campanhas".to_string()]);
}

// ============================================================================
// 1. Mutex poison recovery (`sync_util::lock_or_recover`)
// ============================================================================

#[test]
fn mutex_lock_or_recover_handles_normal_access() {
    use crate::sync_util::lock_or_recover;
    use std::sync::Mutex;

    let m = Mutex::new(41u32);
    {
        let mut g = lock_or_recover(&m, "test-normal");
        *g += 1;
    }
    assert_eq!(*lock_or_recover(&m, "test-normal"), 42);
}

#[test]
fn mutex_lock_or_recover_recovers_after_thread_panic() {
    use crate::sync_util::lock_or_recover;
    use std::sync::{Arc, Mutex};

    let shared = Arc::new(Mutex::new(String::from("estado-antes")));
    let killer = Arc::clone(&shared);
    let handle = std::thread::spawn(move || {
        let mut g = killer.lock().unwrap();
        g.push_str("-mutado");
        panic!("simulated panic while holding lock");
    });
    assert!(handle.join().is_err());
    assert!(shared.is_poisoned());

    let recovered = lock_or_recover(&shared, "test-poisoned");
    assert_eq!(*recovered, "estado-antes-mutado");
}

#[test]
fn mutex_lock_or_recover_allows_subsequent_mutations_after_recovery() {
    use crate::sync_util::lock_or_recover;
    use std::sync::{Arc, Mutex};

    let shared = Arc::new(Mutex::new(vec![1i32, 2]));
    let killer = Arc::clone(&shared);
    let _ = std::thread::spawn(move || {
        let mut g = killer.lock().unwrap();
        g.push(3);
        panic!("poison");
    })
    .join();

    {
        let mut g = lock_or_recover(&shared, "test-mutate");
        g.push(4);
    }
    assert_eq!(*lock_or_recover(&shared, "test-mutate"), vec![1, 2, 3, 4]);
}

#[test]
fn mutex_lock_or_recover_clears_poison_so_subsequent_locks_return_ok() {
    use crate::sync_util::{lock_or_recover, lock_or_recover_with_flag};
    use std::sync::{Arc, Mutex};

    let shared = Arc::new(Mutex::new(10u32));
    let killer = Arc::clone(&shared);
    let handle = std::thread::spawn(move || {
        let mut g = killer.lock().unwrap();
        *g = 20;
        panic!("poison once");
    });
    assert!(handle.join().is_err());
    assert!(shared.is_poisoned());

    // First recovery reports `recovered == true` and clears the poison bit
    {
        let (mut g, recovered) = lock_or_recover_with_flag(&shared, "test-clear-poison");
        assert!(recovered);
        assert_eq!(*g, 20);
        *g = 30;
    }
    assert!(!shared.is_poisoned());

    // Second raw lock MUST return Ok(_) rather than Err(PoisonError)
    let raw_guard = shared.lock();
    assert!(raw_guard.is_ok());
    assert_eq!(*raw_guard.unwrap(), 30);

    // Subsequent lock_or_recover_with_flag reports `recovered == false`
    let (g2, recovered2) = lock_or_recover_with_flag(&shared, "test-clear-poison");
    assert!(!recovered2);
    assert_eq!(*g2, 30);
    drop(g2);
    assert_eq!(*lock_or_recover(&shared, "test-clear-poison"), 30);
}

// ============================================================================
// 2. Auto-tiling, viewport clamping, and geometry math
// ============================================================================

#[test]
fn compute_tile_rects_handles_zero_and_caps_above_four() {
    use crate::web::compute_tile_rects;

    assert!(compute_tile_rects(1920, 1080, 0).is_empty());
    let r5 = compute_tile_rects(2560, 1440, 5);
    let r9 = compute_tile_rects(2560, 1440, 9);
    assert_eq!(r5.len(), 4);
    assert_eq!(r5, r9);
}

#[test]
fn compute_tile_rects_stacks_vertically_on_portrait_monitors() {
    use crate::web::compute_tile_rects;

    let rects = compute_tile_rects(1080, 1920, 2);
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0].left, 0);
    assert_eq!(rects[1].left, 0);
    assert_eq!(rects[0].width, 1080);
    assert_eq!(rects[1].width, 1080);
    assert!(rects[1].top >= rects[0].top + rects[0].height);
}

#[test]
fn compute_tile_rects_switches_3_window_layout_at_2200px_threshold() {
    use crate::web::compute_tile_rects;

    // 2199px -> 2 top + 1 full-width bottom
    let narrow = compute_tile_rects(2199, 1200, 3);
    assert_eq!(narrow[2].width, 2199);
    assert!(narrow[2].top > 0);

    // 2200px -> 3 full-height side-by-side columns
    let wide = compute_tile_rects(2200, 1200, 3);
    assert!(wide.iter().all(|r| r.top == 0 && r.height == 1200));
    assert_eq!(wide[0].width + wide[1].width + wide[2].width + 8, 2200);
}

#[test]
fn compute_tile_rects_enforces_minimum_canvas_floor() {
    use crate::web::compute_tile_rects;

    let rects = compute_tile_rects(100, 50, 1);
    assert_eq!(rects[0].width, 320);
    assert_eq!(rects[0].height, 240);
}

#[test]
fn clamp_viewport_enforces_floor_960x640_ceiling_and_even_dimensions() {
    use crate::config::clamp_viewport;

    assert_eq!(clamp_viewport(-50, -10), (960, 640));
    assert_eq!(clamp_viewport(0, 0), (960, 640));
    assert_eq!(clamp_viewport(960, 640), (960, 640));
    assert_eq!(clamp_viewport(961, 641), (960, 640));
    assert_eq!(clamp_viewport(5120, 2880), (3840, 2160));
    assert_eq!(clamp_viewport(1921, 1081), (1920, 1080));
}

#[test]
fn viewer_target_viewport_guards_invalid_scales_and_scales_hidpi() {
    use crate::config::viewer_target_viewport;

    assert_eq!(viewer_target_viewport(1600, 900, f64::NAN, true, true), (1600, 900));
    assert_eq!(viewer_target_viewport(1600, 900, 0.0, true, true), (1600, 900));
    assert_eq!(viewer_target_viewport(1600, 900, 0.2, true, true), (1600, 900));
    assert_eq!(viewer_target_viewport(1280, 720, 1.5, true, true), (1920, 1080));
    assert_eq!(viewer_target_viewport(1920, 1080, 2.0, true, true), (3840, 2160));
    // Floor still holds after scaling tiny logical window
    assert_eq!(viewer_target_viewport(400, 300, 1.25, true, true), (960, 640));
}

#[test]
fn parse_geometry_validates_format_and_non_zero_bounds() {
    use crate::config::parse_geometry;

    assert_eq!(parse_geometry(" 1600x1000 "), Some((1600, 1000)));
    assert_eq!(parse_geometry("0x1000"), None);
    assert_eq!(parse_geometry("1600x0"), None);
    assert_eq!(parse_geometry("1600X1000"), None);
    assert_eq!(parse_geometry("-10x20"), None);
    assert_eq!(parse_geometry(""), None);
}

// ============================================================================
// 3. Config, station_monitors, layout precedence & identifiers
// ============================================================================

#[test]
fn load_config_falls_back_to_defaults_when_missing_or_corrupt() {
    let (root, paths) = temp_paths("cfg-fallback");
    let def = paths.load_config();
    assert_eq!(def.geometry, crate::config::DEFAULT_GEOMETRY);
    assert_eq!(def.heavy_slots, 2);

    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_toml(), "not valid toml = [[[").unwrap();
    let corrupt = paths.load_config();
    assert_eq!(corrupt.geometry, crate::config::DEFAULT_GEOMETRY);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn resolve_layout_explicit_workspaces_beats_station_and_legacy() {
    let (root, paths) = temp_paths("explicit-ws");
    let cfg = BenchConfig {
        station: Some(9),
        workspaces: Some(vec![31, 32, 33]),
        ..Default::default()
    };
    let layout = resolve_layout(&paths, &cfg, &[]);
    assert_eq!(layout.mode, LayoutMode::Classic);
    assert_eq!(layout.station, None);
    assert_eq!(layout.workspaces, vec![31, 32, 33]);
    assert_eq!(layout.vault_workspace, 31);
    assert_eq!(layout.label(), "31–33");
    assert!(layout.contains(32));
    assert!(!layout.contains(25));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn resolve_layout_defaults_to_classic_6_to_11_without_station_or_legacy() {
    let (root, paths) = temp_paths("classic-default");
    let cfg = BenchConfig::default();
    let layout = resolve_layout(&paths, &cfg, &[]);
    assert_eq!(layout.mode, LayoutMode::Classic);
    assert_eq!(layout.workspaces, vec![6, 7, 8, 9, 10, 11]);
    assert_eq!(layout.vault_workspace, 6);
    assert_eq!(layout.label(), "6–11");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn resolve_station_layout_reads_station_workspace_map_and_vault_preference() {
    use crate::config::resolve_station_layout;

    let (root, paths) = temp_paths("station-map");
    let station_state_dir = paths.state_dir.parent().unwrap().join("omarchy/station");
    fs::create_dir_all(&station_state_dir).unwrap();
    fs::write(
        station_state_dir.join("workspace-map.json"),
        r#"{"mapping":{"outputs":["DP-2","HDMI-A-1"]}}"#,
    )
    .unwrap();

    let monitors = vec![
        ("DP-2".into(), 1920, 1080, "Dell U2720Q".into()),
        ("HDMI-A-1".into(), 2560, 1440, "LG Ultragear".into()),
    ];
    // Station 4 with 2 outputs -> workspaces [(4-1)*2+1, (4-1)*2+2] = [7, 8]
    let l1 = resolve_station_layout(&paths, 4, None, &monitors);
    assert_eq!(l1.workspaces, vec![7, 8]);
    assert_eq!(l1.vault_workspace, 8); // widest monitor
    assert!(l1.label().contains("Station 4"));

    // Explicit vault_monitor by description substring picks DP-2 (ws 7)
    let l2 = resolve_station_layout(&paths, 4, Some("u2720q"), &monitors);
    assert_eq!(l2.vault_workspace, 7);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn apply_station_monitors_deduplicates_matches_case_insensitively_and_handles_no_match() {
    use crate::config::{apply_station_monitors, resolve_station_layout};

    let (root, paths) = temp_paths("apply-sm");
    let monitors = vec![
        ("HDMI-A-1".into(), 1920, 1080, "Mon1".into()),
        ("DP-1".into(), 2560, 1440, "Mon2".into()),
        ("DP-3".into(), 3440, 1440, "Mon3".into()),
    ];
    let base = resolve_station_layout(&paths, 8, None, &monitors);

    // Case-insensitive + duplicate removal + vault_workspace relocated to first kept
    let mut cfg = BenchConfig::default();
    cfg.station_monitors.insert(
        "8".into(),
        vec!["dp-1".into(), "DP-1".into(), "hdmi-a-1".into()],
    );
    let filtered = apply_station_monitors(&cfg, base.clone());
    assert!(filtered.packed);
    assert_eq!(filtered.workspaces, vec![23, 22]);
    assert_eq!(filtered.vault_workspace, 23);

    // Non-matching monitors keep original layout untouched
    let mut cfg_miss = BenchConfig::default();
    cfg_miss
        .station_monitors
        .insert("8".into(), vec!["MISSING-1".into()]);
    let untouched = apply_station_monitors(&cfg_miss, base.clone());
    assert!(!untouched.packed);
    assert_eq!(untouched.workspaces, base.workspaces);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn parse_legacy_workspaces_rejects_comments_and_invalid_ranges() {
    assert_eq!(parse_legacy_workspaces("# comment\n\n7-9\n", ""), Some(vec![7, 8, 9]));
    assert_eq!(parse_legacy_workspaces("10-5", ""), None);
    assert_eq!(parse_legacy_workspaces("0-5", ""), None);
    assert_eq!(parse_legacy_workspaces("1-15", ""), None);
    assert_eq!(parse_legacy_workspaces("not-a-range", ""), None);
}

#[test]
fn validate_and_normalize_name_enforce_length_and_charset_rules() {
    assert!(validate_name("").is_err());
    assert!(validate_name("-leading").is_err());
    assert!(validate_name("a_b").is_err());
    assert!(validate_name(&"a".repeat(40)).is_ok());
    assert!(validate_name(&"a".repeat(41)).is_err());

    let long_raw = format!("{}---extra-tail", "a".repeat(39));
    let norm = normalize_name(&long_raw).unwrap();
    assert!(norm.len() <= 40);
    assert!(!norm.ends_with('-'));
    assert!(normalize_name("!!!").is_err());
}

// ============================================================================
// 4. CLI parsing and dispatch (`main.rs`)
// ============================================================================

#[test]
fn resolve_here_target_honors_here_flag_and_defaults() {
    use crate::resolve_here_target;

    assert_eq!(resolve_here_target(true, Some("cofre")), "--here");
    assert_eq!(resolve_here_target(true, None), "--here");
    assert_eq!(resolve_here_target(false, None), "--here");
    assert_eq!(resolve_here_target(false, Some("dailywork")), "dailywork");
}

#[test]
fn rewrite_multicall_argv_routes_web_mcp_and_regular_invocations() {
    use crate::rewrite_multicall_argv;

    assert_eq!(
        rewrite_multicall_argv(vec![
            "/usr/local/bin/agent-bench-web".into(),
            "--bench".into(),
            "cofre".into(),
        ]),
        vec!["agent-bench", "web", "--bench", "cofre"]
    );
    assert_eq!(
        rewrite_multicall_argv(vec!["agent-bench-mcp".into(), "--tools".into(), "click".into()]),
        vec!["agent-bench", "mcp", "--tools", "click"]
    );
    assert_eq!(
        rewrite_multicall_argv(vec!["agent-bench".into(), "list".into()]),
        vec!["agent-bench", "list"]
    );
}

#[test]
fn cli_parses_web_subcommand_and_converts_to_expected_json_payload() {
    use crate::{Cli, Cmd};
    use clap::Parser;

    let cli = Cli::try_parse_from([
        "agent-bench",
        "web",
        "--bench",
        "cofre",
        "--mission",
        "checkout",
        "finish",
        "--keep-tab",
        "T1",
        "--reason",
        "aguardando 2FA",
        "--next-step",
        "confirmar codigo",
        "--marks",
        "--offset",
        "10",
        "--limit",
        "50",
        "--vault-item",
        "Item X",
        "--origin",
        "example.com",
    ])
    .unwrap();

    match cli.cmd {
        Cmd::Web(web_args) => {
            let map = web_args.into_json_map().unwrap();
            assert_eq!(map["bench"], "cofre");
            assert_eq!(map["mission"], "checkout");
            assert_eq!(map["action"], "finish");
            assert_eq!(map["marks"], true);
            assert_eq!(map["keep_tabs"], json!(["T1"]));
            assert_eq!(map["reason"], "aguardando 2FA");
            assert_eq!(map["next_step"], "confirmar codigo");
            assert_eq!(map["offset"], 10);
            assert_eq!(map["limit"], 50);
            assert_eq!(map["vault_item"], "Item X");
            assert_eq!(map["origin"], "example.com");
        }
        _ => panic!("expected Cmd::Web"),
    }
}

#[test]
fn cli_web_args_rejects_malformed_steps_json() {
    use crate::{Cli, Cmd};
    use clap::Parser;

    let cli = Cli::try_parse_from([
        "agent-bench",
        "web",
        "--bench",
        "cofre",
        "--mission",
        "m1",
        "batch",
        "--steps-json",
        "{broken json",
    ])
    .unwrap();

    match cli.cmd {
        Cmd::Web(web_args) => assert!(web_args.into_json_map().is_err()),
        _ => panic!("expected Cmd::Web"),
    }
}

#[test]
fn cli_parses_global_here_flag_and_subcommand_defaults() {
    use crate::{Cli, Cmd};
    use clap::Parser;

    let cli = Cli::try_parse_from(["agent-bench", "--here", "toggle-control"]).unwrap();
    assert!(cli.here);
    assert!(matches!(cli.cmd, Cmd::ToggleControl { target: None }));

    let cli2 = Cli::try_parse_from(["agent-bench", "ensure"]).unwrap();
    assert!(!cli2.here);
    match cli2.cmd {
        Cmd::Ensure { name, browser, url } => {
            assert_eq!(name, "cofre");
            assert!(!browser);
            assert!(url.is_none());
        }
        _ => panic!("expected Cmd::Ensure"),
    }
}

#[test]
fn cmd_enum_stays_compact_on_stack() {
    use crate::Cmd;

    let sz = std::mem::size_of::<Cmd>();
    assert!(
        sz <= 128,
        "Cmd enum regressed to {sz} bytes (keep WebArgs boxed)"
    );
}

// ============================================================================
// 5. CDP frame parsing & endpoint validation (`web/cdp.rs`)
// ============================================================================

#[test]
fn cdp_response_parser_extracts_result_and_defaults_missing_result() {
    use crate::web::cdp::{CdpFrameOutcome, parse_cdp_response};

    match parse_cdp_response(r#"{"id":7,"result":{"sessionId":"S1"}}"#, 7) {
        CdpFrameOutcome::Matched(Ok(val)) => assert_eq!(val["sessionId"], "S1"),
        other => panic!("unexpected: {other:?}"),
    }

    match parse_cdp_response(r#"{"id":8}"#, 8) {
        CdpFrameOutcome::Matched(Ok(val)) => assert_eq!(val, json!({})),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn cdp_response_parser_decodes_protocol_errors_including_missing_message() {
    use crate::web::cdp::{CdpFrameOutcome, parse_cdp_response};

    match parse_cdp_response(r#"{"id":3,"error":{"code":-32000,"message":"No node found"}}"#, 3) {
        CdpFrameOutcome::Matched(Err(msg)) => assert_eq!(msg, "cdp_error: No node found"),
        other => panic!("unexpected: {other:?}"),
    }

    match parse_cdp_response(r#"{"id":4,"error":{"code":-32000}}"#, 4) {
        CdpFrameOutcome::Matched(Err(msg)) => assert_eq!(msg, "cdp_error: unknown"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn cdp_response_parser_ignores_malformed_json_events_and_wrong_ids() {
    use crate::web::cdp::{CdpFrameOutcome, parse_cdp_response};

    assert_eq!(parse_cdp_response("{not valid json", 1), CdpFrameOutcome::Ignore);
    assert_eq!(parse_cdp_response("", 1), CdpFrameOutcome::Ignore);
    assert_eq!(
        parse_cdp_response(r#"{"method":"Page.loadEventFired","params":{}}"#, 1),
        CdpFrameOutcome::Ignore
    );
    assert_eq!(
        parse_cdp_response(r#"{"id":99,"result":{"ok":true}}"#, 1),
        CdpFrameOutcome::Ignore
    );
    assert_eq!(
        parse_cdp_response(r#"{"id":"not-a-number","result":{}}"#, 1),
        CdpFrameOutcome::Ignore
    );
}

#[test]
fn cdp_validate_ws_url_allows_only_loopback_ws() {
    use crate::web::cdp::validate_cdp_ws_url;

    assert!(validate_cdp_ws_url("ws://127.0.0.1:19001/devtools/browser/abc").is_ok());
    assert!(validate_cdp_ws_url("wss://127.0.0.1:19001/devtools/browser/abc").is_err());
    assert!(validate_cdp_ws_url("http://127.0.0.1:19001/json/version").is_err());
    assert!(validate_cdp_ws_url("ws://localhost:19001/devtools/browser/abc").is_err());
    assert!(validate_cdp_ws_url("ws://192.168.1.10:19001/devtools/browser/abc").is_err());
    assert!(validate_cdp_ws_url("not-a-url").is_err());
}

// ============================================================================
// 6. Web state, batch cache, AX observation, snapshots, popups, keys, schema
// ============================================================================

#[test]
fn batch_cache_reusable_checks_scan_flag_and_tab_match() {
    use crate::web::dispatch::BatchCache;

    let empty = BatchCache::default();
    assert!(empty.reusable(false, None).is_none());

    let warm = BatchCache {
        tab: Some("T1".into()),
        sid: Some("S1".into()),
        tab_url: Some("https://example.com".into()),
    };
    assert_eq!(
        warm.reusable(false, None),
        Some(("T1".into(), "S1".into(), Some("https://example.com".into())))
    );
    assert_eq!(
        warm.reusable(false, Some("T1")),
        Some(("T1".into(), "S1".into(), Some("https://example.com".into())))
    );
    assert!(warm.reusable(false, Some("T2")).is_none());
    assert!(warm.reusable(true, Some("T1")).is_none());
}

#[test]
fn reconcile_browser_restart_preserves_fresh_checkpoints_and_drops_expired() {
    use crate::web::state::{
        CheckpointData, MissionState, TabRecord, reconcile_browser_restart,
    };

    let now = 1_000_000.0;
    let mut state = MissionState {
        browser: "ws://127.0.0.1:19001/old".into(),
        ..Default::default()
    };
    state.tabs.insert(
        "T_FRESH".into(),
        TabRecord {
            checkpoint: Some(CheckpointData {
                reason: "form aberto".into(),
                next_step: "enviar".into(),
                at: now - 3600.0,
            }),
            ..Default::default()
        },
    );
    state.tabs.insert(
        "T_EXPIRED".into(),
        TabRecord {
            checkpoint: Some(CheckpointData {
                reason: "antigo".into(),
                next_step: "ignorar".into(),
                at: now - 100_000.0,
            }),
            ..Default::default()
        },
    );

    // Same browser -> no restart, tabs untouched
    assert!(!reconcile_browser_restart(
        &mut state,
        "m1",
        "ws://127.0.0.1:19001/old",
        now
    ));
    assert_eq!(state.tabs.len(), 2);

    // Different browser -> restarts, clears tabs, preserves only fresh checkpoint
    assert!(reconcile_browser_restart(
        &mut state,
        "m1",
        "ws://127.0.0.1:19001/new",
        now
    ));
    assert!(state.tabs.is_empty());
    assert_eq!(state.browser, "ws://127.0.0.1:19001/new");
    assert_eq!(state.preserved_checkpoints.len(), 1);
    assert_eq!(state.preserved_checkpoints[0].tab, "T_FRESH");
}

#[test]
fn bench_mission_snapshot_matches_summaries_and_checkpoints_while_ignoring_corrupt_files() {
    use crate::web::state::{
        CheckpointData, MissionState, StoredSnapshot, TabRecord, bench_mission_snapshot,
        live_mission_summaries, pending_checkpoints,
    };

    let (root, paths) = temp_paths("mission-snap");
    let dir = paths.bench_state("cofre").join("web-missions");
    fs::create_dir_all(&dir).unwrap();
    let now = crate::config::unix_now();

    let mut st = MissionState {
        browser: "ws://127.0.0.1:19001/b1".into(),
        last_action: Some("observe".into()),
        last_updated: now,
        ..Default::default()
    };
    st.tabs.insert(
        "T1".into(),
        TabRecord {
            checkpoint: Some(CheckpointData {
                reason: "revisar pedido".into(),
                next_step: "clicar pagar".into(),
                at: now,
            }),
            snapshots: vec![StoredSnapshot {
                token: "tok".into(),
                url: "https://example.com".into(),
                frame_id: "F1".into(),
                items: vec![json!({"id":"dom:1","name":"ok"})],
                refs: Default::default(),
            }],
            ..Default::default()
        },
    );
    fs::write(dir.join("checkout.json"), serde_json::to_vec(&st).unwrap()).unwrap();
    fs::write(dir.join("broken.json"), b"{not json").unwrap();
    fs::write(dir.join("web.lock"), b"").unwrap();

    let (summaries, cps) = bench_mission_snapshot(&paths, "cofre");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].mission, "checkout");
    assert!(summaries[0].has_pending);
    assert_eq!(cps.len(), 1);
    assert_eq!(cps[0].reason, "revisar pedido");

    // Public single-purpose wrappers return identical data
    assert_eq!(live_mission_summaries(&paths, "cofre").len(), summaries.len());
    assert_eq!(pending_checkpoints(&paths, "cofre").len(), cps.len());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn bench_mission_snapshot_sorts_checkpoints_deterministically_by_mission_tab_at() {
    use crate::web::state::{
        CheckpointData, MissionState, PendingCheckpoint, TabRecord, bench_mission_snapshot,
        pending_checkpoints,
    };

    let (root, paths) = temp_paths("mission-cp-sort");
    let dir = paths.bench_state("cofre").join("web-missions");
    fs::create_dir_all(&dir).unwrap();
    let now = crate::config::unix_now();

    // Write mission files in reverse alphabetical order with unsorted preserved_checkpoints
    let mut z_state = MissionState {
        last_updated: now,
        preserved_checkpoints: vec![
            PendingCheckpoint {
                mission: "zebra".into(),
                tab: "T2".into(),
                reason: "later".into(),
                next_step: "step2".into(),
                at: now - 10.0,
            },
            PendingCheckpoint {
                mission: "zebra".into(),
                tab: "T2".into(),
                reason: "earlier".into(),
                next_step: "step1".into(),
                at: now - 50.0,
            },
        ],
        ..Default::default()
    };
    z_state.tabs.insert(
        "T1".into(),
        TabRecord {
            checkpoint: Some(CheckpointData {
                reason: "z-tab1".into(),
                next_step: "go".into(),
                at: now - 20.0,
            }),
            ..Default::default()
        },
    );
    fs::write(dir.join("zebra.json"), serde_json::to_vec(&z_state).unwrap()).unwrap();

    let mut a_state = MissionState {
        last_updated: now,
        preserved_checkpoints: vec![PendingCheckpoint {
            mission: "alpha".into(),
            tab: "T9".into(),
            reason: "a-t9".into(),
            next_step: "go".into(),
            at: now - 30.0,
        }],
        ..Default::default()
    };
    a_state.tabs.insert(
        "T1".into(),
        TabRecord {
            checkpoint: Some(CheckpointData {
                reason: "a-t1".into(),
                next_step: "go".into(),
                at: now - 5.0,
            }),
            ..Default::default()
        },
    );
    fs::write(dir.join("alpha.json"), serde_json::to_vec(&a_state).unwrap()).unwrap();

    let (summaries, cps) = bench_mission_snapshot(&paths, "cofre");
    let summary_names: Vec<&str> = summaries.iter().map(|s| s.mission.as_str()).collect();
    assert_eq!(summary_names, vec!["alpha", "zebra"]);

    let keys: Vec<(&str, &str, &str)> = cps
        .iter()
        .map(|c| (c.mission.as_str(), c.tab.as_str(), c.reason.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("alpha", "T1", "a-t1"),
            ("alpha", "T9", "a-t9"),
            ("zebra", "T1", "z-tab1"),
            ("zebra", "T2", "earlier"),
            ("zebra", "T2", "later"),
        ]
    );

    let standalone = pending_checkpoints(&paths, "cofre");
    let standalone_keys: Vec<(&str, &str, &str)> = standalone
        .iter()
        .map(|c| (c.mission.as_str(), c.tab.as_str(), c.reason.as_str()))
        .collect();
    assert_eq!(standalone_keys, keys);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn resolve_mission_tab_handles_auto_select_and_error_codes() {
    use crate::web::state::{MissionState, TabRecord, resolve_mission_tab};
    use std::collections::HashMap;

    let mut state = MissionState::default();
    state.tabs.insert("T1".into(), TabRecord::default());
    let mut live = HashMap::new();
    live.insert("T1".into(), json!({ "url": "https://a.test" }));

    assert_eq!(resolve_mission_tab(&state, &live, None).unwrap(), "T1");
    assert_eq!(resolve_mission_tab(&state, &live, Some("T1")).unwrap(), "T1");
    assert!(
        resolve_mission_tab(&state, &live, Some("OTHER"))
            .unwrap_err()
            .to_string()
            .contains("tab_not_owned")
    );

    // Closed tab
    let empty_live = HashMap::new();
    assert!(
        resolve_mission_tab(&state, &empty_live, Some("T1"))
            .unwrap_err()
            .to_string()
            .contains("tab_closed")
    );

    // Multiple live tabs without explicit --tab -> tab_required
    state.tabs.insert("T2".into(), TabRecord::default());
    live.insert("T2".into(), json!({ "url": "https://b.test" }));
    assert!(
        resolve_mission_tab(&state, &live, None)
            .unwrap_err()
            .to_string()
            .contains("tab_required")
    );
}

#[test]
fn parse_ax_nodes_filters_ignored_and_detects_spa_focusable_controls() {
    use crate::web::observe::parse_ax_nodes;

    let nodes = vec![
        json!({ "nodeId": "1", "ignored": true, "role": { "value": "button" }, "name": { "value": "Hidden" } }),
        json!({ "nodeId": "2", "role": { "value": "InlineTextBox" }, "name": { "value": "Skip" } }),
        json!({
            "nodeId": "3",
            "backendDOMNodeId": 42,
            "role": { "value": "button" },
            "name": { "value": "Enviar" },
            "properties": [
                { "name": "disabled", "value": { "value": false } },
                { "name": "ignoredProp", "value": { "value": 123 } }
            ]
        }),
        json!({
            "nodeId": "4",
            "backendDOMNodeId": 99,
            "role": { "value": "generic" },
            "name": { "value": "Card clicavel" },
            "properties": [
                { "name": "focusable", "value": { "value": true } }
            ]
        }),
        json!({
            "nodeId": "5",
            "role": { "value": "StaticText" },
            "name": { "value": "Apenas texto" },
            "value": { "value": "v1" }
        }),
    ];

    let (items, refs) = parse_ax_nodes(&nodes, "deadbeef");
    assert_eq!(items.len(), 3);
    assert_eq!(refs.len(), 3);
    assert_eq!(items[0]["id"], "dom:42");
    assert_eq!(items[0]["actionable"], true);
    assert_eq!(items[0]["disabled"], false);
    assert!(items[0].get("ignoredProp").is_none());
    // React focusable named generic div promoted to actionable!
    assert_eq!(items[1]["id"], "dom:99");
    assert_eq!(items[1]["actionable"], true);
    // StaticText without backendDOMNodeId gets ax: identity and is not actionable
    assert_eq!(items[2]["id"], "ax:deadbeef:5");
    assert_eq!(items[2]["actionable"], false);
    assert_eq!(items[2]["value"], "v1");
}

#[test]
fn filter_and_paginate_items_supports_ascii_unicode_and_json_syntax_queries() {
    use crate::web::observe::filter_and_paginate_items;

    let items = vec![
        json!({ "id": "dom:1", "role": "button", "name": "Confirmar Ação", "actionable": true }),
        json!({ "id": "dom:2", "role": "link", "name": "Cancelar", "actionable": true }),
        json!({ "id": "dom:3", "role": "textbox", "name": "Observação", "actionable": true }),
    ];

    // Empty query pagination
    let (tot, page, next) = filter_and_paginate_items(&items, "", 0, 2);
    assert_eq!(tot, 3);
    assert_eq!(page.len(), 2);
    assert_eq!(next, Some(2));

    // ASCII case-insensitive query
    let (tot, page, next) = filter_and_paginate_items(&items, "cancelar", 0, 10);
    assert_eq!(tot, 1);
    assert_eq!(page[0]["id"], "dom:2");
    assert_eq!(next, None);

    // Unicode Portuguese accent query
    let (tot, page, _) = filter_and_paginate_items(&items, "ação", 0, 10);
    assert_eq!(tot, 2);
    assert_eq!(page[0]["id"], "dom:1");
    assert_eq!(page[1]["id"], "dom:3");

    // Raw JSON syntax fallback query
    let (tot, page, _) = filter_and_paginate_items(&items, r#""role":"link""#, 0, 10);
    assert_eq!(tot, 1);
    assert_eq!(page[0]["id"], "dom:2");
}

#[test]
fn diff_snapshots_detects_added_changed_removed_and_unchanged() {
    use crate::web::observe::diff_snapshots;
    use crate::web::state::StoredSnapshot;
    use std::collections::HashMap;

    let prev = StoredSnapshot {
        token: "s1".into(),
        url: "https://app.test".into(),
        frame_id: "F1".into(),
        items: vec![
            json!({ "id": "dom:1", "name": "Same" }),
            json!({ "id": "dom:2", "name": "Old", "value": "a" }),
            json!({ "id": "dom:3", "name": "Gone" }),
        ],
        refs: HashMap::new(),
    };
    let curr = StoredSnapshot {
        token: "s2".into(),
        url: "https://app.test".into(),
        frame_id: "F1".into(),
        items: vec![
            json!({ "id": "dom:1", "name": "Same" }),
            json!({ "id": "dom:2", "name": "Old", "value": "b" }),
            json!({ "id": "dom:4", "name": "New" }),
        ],
        refs: HashMap::new(),
    };

    let (changes, summary) = diff_snapshots(&prev, &curr, "");
    assert_eq!(summary["status"], "compared");
    assert_eq!(summary["base"], "s1");
    assert_eq!(summary["added"], 1);
    assert_eq!(summary["changed"], 1);
    assert_eq!(summary["removed"], 1);
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(changes.len(), 3);
}

#[test]
fn read_stored_snapshot_enforces_tab_and_snapshot_errors() {
    use crate::web::observe::read_stored_snapshot;
    use crate::web::state::{MissionState, StoredSnapshot, TabRecord};
    use std::collections::HashMap;

    let mut state = MissionState::default();
    assert!(
        read_stored_snapshot(&state, "T1", &json!({}))
            .unwrap_err()
            .to_string()
            .contains("tab_not_owned")
    );

    state.tabs.insert("T1".into(), TabRecord::default());
    assert!(
        read_stored_snapshot(&state, "T1", &json!({}))
            .unwrap_err()
            .to_string()
            .contains("stale_snapshot")
    );

    state.tabs.get_mut("T1").unwrap().snapshots.push(StoredSnapshot {
        token: "tok-ok".into(),
        url: "https://app.test".into(),
        frame_id: "F1".into(),
        items: vec![json!({ "id": "dom:1", "name": "Botao" })],
        refs: HashMap::new(),
    });
    state.tabs.get_mut("T1").unwrap().latest_snapshot = Some("tok-ok".into());

    let res = read_stored_snapshot(&state, "T1", &json!({})).unwrap();
    assert_eq!(res["source"], "stored");
    assert_eq!(res["total"], 1);
    assert_eq!(res["snapshot"], "tok-ok");

    assert!(
        read_stored_snapshot(&state, "T1", &json!({ "snapshot": "expired-id" }))
            .unwrap_err()
            .to_string()
            .contains("stale_snapshot")
    );
}

#[test]
fn operate_popups_discovers_and_adopts_opener_matched_popups() {
    use crate::web::interact::operate_popups;
    use crate::web::state::{MissionState, TabRecord};
    use std::collections::HashMap;

    let mut state = MissionState::default();
    state.tabs.insert("OPENER".into(), TabRecord::default());

    let mut live_pages = HashMap::new();
    live_pages.insert("OPENER".into(), json!({ "url": "https://app.test" }));
    live_pages.insert(
        "POP1".into(),
        json!({ "openerId": "OPENER", "url": "https://auth.test", "title": "Login" }),
    );
    live_pages.insert(
        "OTHER".into(),
        json!({ "openerId": "SOMEONE_ELSE", "url": "https://other.test" }),
    );

    let list = operate_popups(&mut state, &live_pages, "OPENER", "popups", &json!({})).unwrap();
    let popups = list["popups"].as_array().unwrap();
    assert_eq!(popups.len(), 1);
    assert_eq!(popups[0]["tab"], "POP1");
    let pref = popups[0]["popup"].as_str().unwrap().to_string();

    let adopted = operate_popups(
        &mut state,
        &live_pages,
        "OPENER",
        "adopt",
        &json!({ "popup": pref }),
    )
    .unwrap();
    assert_eq!(adopted["tab"], "POP1");
    assert_eq!(adopted["opened_by"], "OPENER");
    assert!(state.tabs.contains_key("POP1"));

    // Second adopt of consumed ref fails with popup_not_discovered
    assert!(
        operate_popups(
            &mut state,
            &live_pages,
            "OPENER",
            "adopt",
            &json!({ "popup": "missing" }),
        )
        .unwrap_err()
        .to_string()
        .contains("popup_not_discovered")
    );
}

#[test]
fn key_spec_maps_all_supported_keys_and_rejects_unknown() {
    use crate::web::interact::key_spec;

    assert_eq!(key_spec("Enter").unwrap(), ("Enter", "Enter", 13));
    assert_eq!(key_spec("Space").unwrap(), (" ", "Space", 32));
    assert_eq!(key_spec("Escape").unwrap(), ("Escape", "Escape", 27));
    for k in [
        "Tab",
        "Backspace",
        "Delete",
        "ArrowDown",
        "ArrowUp",
        "ArrowLeft",
        "ArrowRight",
        "Home",
        "End",
    ] {
        assert!(key_spec(k).is_ok(), "{k} should be supported");
    }
    assert!(
        key_spec("Ctrl+Alt+Del")
            .unwrap_err()
            .to_string()
            .contains("key_invalid")
    );
}

#[test]
fn url_and_page_hash_helpers_validate_schemes_and_strip_query_fragments() {
    use crate::web::state::{page_hash, require_url, same_page};

    assert_eq!(require_url("about:blank").unwrap(), "about:blank");
    assert_eq!(
        require_url("https://example.com/path").unwrap(),
        "https://example.com/path"
    );
    assert!(require_url("javascript:alert(1)").is_err());
    assert!(require_url("file:///etc/passwd").is_err());
    assert!(require_url("ftp://example.com/file").is_err());
    assert!(require_url("http://").is_err());
    assert!(require_url("").is_err());

    assert!(same_page(
        "https://web.whatsapp.com/",
        "https://web.whatsapp.com/send?phone=1"
    ));
    assert!(!same_page("https://a.test/1", "https://a.test/2"));

    assert_eq!(
        page_hash("https://example.com/form?a=1#top"),
        page_hash("https://example.com/form?b=2")
    );
    assert_ne!(
        page_hash("https://example.com/form"),
        page_hash("https://example.com/other")
    );
    assert_eq!(page_hash("not-a-url"), None);
}

#[test]
fn screenshot_path_and_unique_file_never_overwrite_and_append_png() {
    use crate::web::observe::{resolve_screenshot_path, write_unique_file};
    use std::os::unix::fs::PermissionsExt;

    let (root, paths) = temp_paths("shots");
    let custom = root.join("sub/capture");
    let resolved =
        resolve_screenshot_path(&paths, "cofre", "m1", Some(custom.to_str().unwrap())).unwrap();
    assert_eq!(resolved.extension().and_then(|e| e.to_str()), Some("png"));

    let p1 = write_unique_file(&resolved, b"PNG1").unwrap();
    let p2 = write_unique_file(&resolved, b"PNG2").unwrap();
    let p3 = write_unique_file(&resolved, b"PNG3").unwrap();
    assert_ne!(p1, p2);
    assert_ne!(p2, p3);
    assert_eq!(fs::read(&p1).unwrap(), b"PNG1");
    assert_eq!(fs::read(&p2).unwrap(), b"PNG2");
    assert_eq!(fs::read(&p3).unwrap(), b"PNG3");
    assert_eq!(fs::metadata(&p1).unwrap().permissions().mode() & 0o777, 0o600);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn web_tool_schema_preserves_contract_actions_and_required_fields() {
    let schema = crate::web::web_tool_schema();
    assert_eq!(schema["name"], "bench_web");
    let req = schema
        .pointer("/inputSchema/required")
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(req, &vec![json!("bench"), json!("mission"), json!("action")]);
    let actions: Vec<&str> = schema
        .pointer("/inputSchema/properties/action/enum")
        .and_then(|v| v.as_array())
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(actions.len(), 21);
    for expected in ["open", "observe", "read", "click", "fill", "fill-secret", "batch", "finish"] {
        assert!(actions.contains(&expected), "missing action {expected}");
    }
}

#[test]
fn validate_secret_origin_rejects_empty_origin_and_allows_localhost_http() {
    use crate::web::validate_secret_origin;

    assert!(
        validate_secret_origin("https://example.com", "   ")
            .unwrap_err()
            .to_string()
            .contains("origin_required")
    );
    assert!(
        validate_secret_origin("not-a-url", "example.com")
            .unwrap_err()
            .to_string()
            .contains("origin_invalid")
    );
    assert_eq!(
        validate_secret_origin("http://localhost:3000/login", "localhost").unwrap(),
        "localhost"
    );
}

// ============================================================================
// 7. Heavy GPU queue (`fila.rs`)
// ============================================================================

#[test]
fn fila_blocks_when_all_heavy_slots_occupied_or_during_warmup() {
    use crate::fila::{FilaState, SUBIDA_SECS, Vaga, capacity_block_with_vram};

    let cfg = BenchConfig {
        heavy_slots: 2,
        vram_min_free_mib: 9000,
        ..Default::default()
    };

    // During warmup (< SUBIDA_SECS) -> subida_da_ultima_vaga
    let warming = FilaState {
        vagas: vec![Vaga {
            bench: "job1".into(),
            motivo: "render".into(),
            desde: 950.0,
            renovado: 990.0,
            automatico: false,
        }],
        espera: vec![],
    };
    let blk = capacity_block_with_vram(&warming, &cfg, 950.0 + SUBIDA_SECS - 10.0, Some(20_000))
        .unwrap();
    assert_eq!(blk.codigo, "subida_da_ultima_vaga");

    // Unknown VRAM (None) after warmup allows 2nd slot
    assert!(capacity_block_with_vram(&warming, &cfg, 950.0 + SUBIDA_SECS + 1.0, None).is_none());

    // All 2 slots occupied -> vagas_ocupadas
    let full = FilaState {
        vagas: vec![
            Vaga {
                bench: "job1".into(),
                motivo: "a".into(),
                desde: 100.0,
                renovado: 990.0,
                automatico: false,
            },
            Vaga {
                bench: "job2".into(),
                motivo: "b".into(),
                desde: 200.0,
                renovado: 990.0,
                automatico: false,
            },
        ],
        espera: vec![],
    };
    let blk_full = capacity_block_with_vram(&full, &cfg, 1000.0, Some(24_000)).unwrap();
    assert_eq!(blk_full.codigo, "vagas_ocupadas");
}

#[test]
fn fila_waiting_reason_and_is_heavy_active_respect_ttls() {
    use crate::fila::{
        ESPERA_TTL_SECS, Espera, FilaState, TTL_SECS, Vaga, is_heavy_active,
        waiting_reason_from_state,
    };

    let (root, paths) = temp_paths("fila-ttl");
    let now = crate::config::unix_now();
    let cfg = BenchConfig {
        heavy_slots: 1,
        ..Default::default()
    };
    let st = FilaState {
        vagas: vec![Vaga {
            bench: "active-job".into(),
            motivo: "blender".into(),
            desde: now - 10.0,
            renovado: now - 5.0,
            automatico: false,
        }],
        espera: vec![
            Espera {
                bench: "queued-job".into(),
                motivo: "godot".into(),
                desde: now - 20.0,
                visto: now - 10.0,
            },
            Espera {
                bench: "stale-job".into(),
                motivo: "old".into(),
                desde: now - 500.0,
                visto: now - ESPERA_TTL_SECS - 10.0,
            },
        ],
    };

    let reason = waiting_reason_from_state(&st, &cfg, "queued-job", now).unwrap();
    assert!(reason.starts_with("fila #1:"));
    assert!(waiting_reason_from_state(&st, &cfg, "stale-job", now).is_none());
    assert!(waiting_reason_from_state(&st, &cfg, "unknown", now).is_none());

    // Persist state to disk and verify `is_heavy_active`
    fs::create_dir_all(&paths.state_dir).unwrap();
    let mut st2 = st;
    st2.vagas.push(Vaga {
        bench: "expired-vaga".into(),
        motivo: "done".into(),
        desde: now - TTL_SECS - 100.0,
        renovado: now - TTL_SECS - 50.0,
        automatico: false,
    });
    fs::write(paths.fila_json(), serde_json::to_vec(&st2).unwrap()).unwrap();

    assert!(is_heavy_active(&paths, "active-job"));
    assert!(is_heavy_active(&paths, "queued-job"));
    assert!(!is_heavy_active(&paths, "stale-job"));
    assert!(!is_heavy_active(&paths, "expired-vaga"));

    let _ = fs::remove_dir_all(root);
}

// ============================================================================
// 8. NativeGuard, CUA request/response guards & seccomp argv validation
// ============================================================================

#[test]
fn cua_normalize_and_guard_handle_edge_cases() {
    let (root, paths) = temp_paths("cua-edges");

    // Non tools/call passes untouched
    let ping = json!({ "method": "ping" });
    assert_eq!(normalize_cua_request(ping.clone()), ping);
    assert!(guard_cua_request(&paths, "cofre", &ping).unwrap().is_none());

    // Explicit delivery_mode is preserved
    let explicit = normalize_cua_request(json!({
        "method": "tools/call",
        "params": { "name": "click", "arguments": { "delivery_mode": "background" } }
    }));
    assert_eq!(
        explicit.pointer("/params/arguments/delivery_mode").and_then(|v| v.as_str()),
        Some("background")
    );

    // Non-PID tool like click requires no NativeGuard
    let click_req = json!({
        "method": "tools/call",
        "params": { "name": "click", "arguments": { "x": 10, "y": 20 } }
    });
    assert!(guard_cua_request(&paths, "cofre", &click_req).unwrap().is_none());

    // Zero/negative PIDs rejected
    let bad_pid = json!({
        "method": "tools/call",
        "params": { "name": "focus_window", "arguments": { "pid": 0 } }
    });
    assert!(
        guard_cua_request(&paths, "cofre", &bad_pid)
            .unwrap_err()
            .to_string()
            .contains("NATIVE_PID_INVALID")
    );

    // Diverging pid & target.pid rejected as ambiguous
    let ambig = json!({
        "method": "tools/call",
        "params": { "name": "focus_window", "arguments": { "pid": 100, "target": { "pid": 200 } } }
    });
    assert!(
        guard_cua_request(&paths, "cofre", &ambig)
            .unwrap_err()
            .to_string()
            .contains("NATIVE_PID_AMBIGUOUS")
    );

    // kill_app without PID rejected
    let kill_no_pid = json!({
        "method": "tools/call",
        "params": { "name": "kill_app", "arguments": {} }
    });
    assert!(
        guard_cua_request(&paths, "cofre", &kill_no_pid)
            .unwrap_err()
            .to_string()
            .contains("NATIVE_PID_INVALID")
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn native_guard_allows_own_cgroup_verifies_server_and_filters_cua_responses() {
    use crate::control::proc_start_ticks;
    use crate::cua::guard::{NativeGuard, filter_cua_response};

    let self_pid = std::process::id() as i32;
    let cg_raw = fs::read_to_string(format!("/proc/{self_pid}/cgroup")).unwrap();
    let self_cg = cg_raw
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap()
        .to_string();
    let self_start = proc_start_ticks(self_pid).unwrap();

    let guard = NativeGuard {
        bench: "cofre".into(),
        cgroup_root: self_cg,
        server_pid: self_pid,
        server_start: self_start,
    };

    assert!(!guard.allows(0));
    assert!(!guard.allows(-5));
    assert!(guard.allows(self_pid));
    assert!(!guard.allows(1)); // PID 1 is outside our cgroup
    assert!(guard.verify_server_unchanged().is_ok());

    let stale_guard = NativeGuard {
        server_start: self_start.wrapping_add(1),
        ..guard
    };
    assert!(stale_guard.verify_server_unchanged().is_err());

    // Restore valid guard and verify response filtering for list_apps and list_windows
    let valid_guard = NativeGuard {
        server_start: self_start,
        ..stale_guard
    };
    let req_apps = json!({ "method": "tools/call", "params": { "name": "list_apps" } });
    let reply_apps = json!({
        "result": {
            "structuredContent": {
                "apps": [
                    { "name": "self", "pid": self_pid, "running": true },
                    { "name": "init", "pid": 1, "running": true },
                    { "name": "stopped-app", "pid": 0, "running": false }
                ]
            }
        }
    });
    let filtered = filter_cua_response(Some(&valid_guard), &req_apps, reply_apps);
    let apps = filtered
        .pointer("/result/structuredContent/apps")
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(apps.len(), 2);
    assert!(apps.iter().any(|a| a["name"] == "self"));
    assert!(apps.iter().any(|a| a["name"] == "stopped-app"));
    assert!(!apps.iter().any(|a| a["name"] == "init"));

    let req_wins = json!({ "method": "tools/call", "params": { "name": "list_windows" } });
    let reply_wins = json!({
        "result": {
            "content": [{
                "type": "text",
                "text": serde_json::to_string(&json!({
                    "windows": [
                        { "title": "mine", "pid": self_pid },
                        { "title": "foreign", "pid": 1 }
                    ]
                })).unwrap()
            }]
        }
    });
    let filtered_wins = filter_cua_response(Some(&valid_guard), &req_wins, reply_wins);
    let wins = filtered_wins
        .pointer("/result/structuredContent/windows")
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(wins.len(), 1);
    assert_eq!(wins[0]["title"], "mine");
}

#[test]
fn uinput_guard_exec_rejects_empty_and_relative_paths() {
    use crate::cua::guard::run_uinput_guard_exec;

    assert!(run_uinput_guard_exec(&[]).is_err());
    assert!(run_uinput_guard_exec(&["relative/bin".into()]).is_err());
}

// ============================================================================
// 9. Hyprland parser, control locks/modes, profiles & workspace balancing
// ============================================================================

#[test]
fn hyprland_event_parser_handles_openwindow_commas_focusedmon_and_malformed() {
    match parse_event_line("focusedmon>>DP-3,24") {
        HyprEvent::FocusedMon { monitor, workspace } => {
            assert_eq!(monitor, "DP-3");
            assert_eq!(workspace, "24");
        }
        other => panic!("unexpected: {other:?}"),
    }
    match parse_event_line("openwindow>>abc123,24,Vncviewer,Title, with, commas") {
        HyprEvent::OpenWindow {
            address,
            workspace,
            class,
            title,
        } => {
            assert_eq!(address, "0xabc123");
            assert_eq!(workspace, "24");
            assert_eq!(class, "Vncviewer");
            assert_eq!(title, "Title, with, commas");
        }
        other => panic!("unexpected: {other:?}"),
    }
    match parse_event_line("closewindow>>0xdeadbeef") {
        HyprEvent::CloseWindow { address } => assert_eq!(address, "0xdeadbeef"),
        other => panic!("unexpected: {other:?}"),
    }
    assert!(matches!(parse_event_line("no-delimiter"), HyprEvent::Other(_)));
    assert!(matches!(parse_event_line("workspacev2>>nan,foo"), HyprEvent::Other(_)));
}

#[test]
fn control_mode_and_file_lock_enforce_exclusive_and_precedence() {
    use crate::control::{ControlMode, FileLock, mode_of};

    let (root, paths) = temp_paths("ctrl");
    let rt = paths.bench_runtime("cofre");
    fs::create_dir_all(&rt).unwrap();

    assert_eq!(mode_of(&paths, "cofre").0, ControlMode::Agente);
    assert_eq!(ControlMode::Agente.as_str(), "agente");

    fs::write(rt.join("human-coop"), b"").unwrap();
    assert_eq!(mode_of(&paths, "cofre").0, ControlMode::Coop);
    assert_eq!(ControlMode::Coop.as_str(), "coop");

    // human-control takes precedence over human-coop
    fs::write(rt.join("human-control"), b"").unwrap();
    assert_eq!(mode_of(&paths, "cofre").0, ControlMode::Humano);
    assert_eq!(ControlMode::Humano.as_str(), "humano");

    // Non-blocking exclusive flock contention between independent open file descriptions
    let lock_path = rt.join("test.lock");
    let lock1 = FileLock::try_exclusive(&lock_path).unwrap();
    assert!(lock1.is_some());
    let lock2 = FileLock::try_exclusive(&lock_path).unwrap();
    assert!(lock2.is_none());
    drop(lock1);
    let lock3 = FileLock::try_exclusive(&lock_path).unwrap();
    assert!(lock3.is_some());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn profile_catalog_protects_cofre_and_updates_existing_entries() {
    let (root, paths) = temp_paths("prof-ops");
    let mut cat = ProfileCatalog::load(&paths);
    assert!(cat.remove(&paths, "cofre").is_err());
    assert!(!cat.remove(&paths, "nao-existe").unwrap());

    cat.register(&paths, "mkt", "Desc inicial", vec!["a".into()])
        .unwrap();
    let updated = cat
        .register(&paths, "mkt", "Desc atualizada", vec!["b".into(), "c".into()])
        .unwrap();
    assert_eq!(updated.description, "Desc atualizada");
    assert_eq!(updated.tags, vec!["b", "c"]);
    assert_eq!(cat.search(Some("ATUALIZADA")).len(), 1);
    assert!(cat.remove(&paths, "mkt").unwrap());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn choose_station_workspace_routes_cofre_to_vault_and_balances_classic() {
    use crate::config::WorkspaceLayout;
    use crate::views::choose_station_workspace;
    use std::collections::BTreeMap;

    let classic = WorkspaceLayout {
        mode: LayoutMode::Classic,
        station: None,
        workspaces: vec![6, 7, 8],
        workspace_monitors: BTreeMap::new(),
        vault_workspace: 6,
        packed: false,
    };
    let areas = BTreeMap::new();
    let mut counts = BTreeMap::new();
    counts.insert(6, 1);
    counts.insert(7, 2);
    counts.insert(8, 0);

    assert_eq!(choose_station_workspace("cofre", &classic, &areas, &counts), 6);
    assert_eq!(choose_station_workspace("job-a", &classic, &areas, &counts), 8);
}

// ============================================================================
// 10. Automated ratchet: forbid `.unwrap()` / `.expect(` in production Rust code
// ============================================================================

#[test]
fn no_production_unwrap_or_lock_unwrap_regression() {
    use std::path::Path;

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_rs(&p, out);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }

    fn strip_comments_and_strings(src: &str) -> Vec<String> {
        let bytes = src.as_bytes();
        let n = bytes.len();
        let mut out = String::with_capacity(n);
        let mut i = 0;
        let mut block_comment = 0usize;
        while i < n {
            let b = bytes[i];
            let next = if i + 1 < n { bytes[i + 1] } else { 0 };
            if block_comment > 0 {
                if b == b'/' && next == b'*' {
                    block_comment += 1;
                    out.push_str("  ");
                    i += 2;
                } else if b == b'*' && next == b'/' {
                    block_comment -= 1;
                    out.push_str("  ");
                    i += 2;
                } else {
                    out.push(if b == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
                continue;
            }
            if b == b'/' && next == b'/' {
                while i < n && bytes[i] != b'\n' {
                    out.push(' ');
                    i += 1;
                }
                continue;
            }
            if b == b'/' && next == b'*' {
                block_comment = 1;
                out.push_str("  ");
                i += 2;
                continue;
            }
            if b == b'r' && (next == b'"' || next == b'#') {
                let mut j = i + 1;
                let mut hashes = 0usize;
                while j < n && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && bytes[j] == b'"' {
                    for _ in i..=j {
                        out.push(' ');
                    }
                    i = j + 1;
                    while i < n {
                        if bytes[i] == b'"'
                            && i + hashes < n
                            && bytes[i + 1..=i + hashes].iter().all(|&c| c == b'#')
                        {
                            for _ in 0..=hashes {
                                out.push(' ');
                            }
                            i += hashes + 1;
                            break;
                        }
                        out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                        i += 1;
                    }
                    continue;
                }
            }
            if b == b'"' {
                out.push(' ');
                i += 1;
                while i < n {
                    if bytes[i] == b'\\' && i + 1 < n {
                        out.push(if bytes[i + 1] == b'\n' { '\n' } else { ' ' });
                        out.push(' ');
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        out.push(' ');
                        i += 1;
                        break;
                    }
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
                continue;
            }
            out.push(b as char);
            i += 1;
        }
        out.lines().map(String::from).collect()
    }

    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src_root, &mut files);
    files.sort();
    assert!(!files.is_empty());

    let mut violations = Vec::new();
    for path in files {
        if path.file_name().and_then(|n| n.to_str()) == Some("tests.rs") {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let raw_lines: Vec<&str> = raw.lines().collect();
        let code_lines = strip_comments_and_strings(&raw);

        let mut pending_cfg_test = false;
        let mut skip_depth: Option<i32> = None;
        let mut depth: i32 = 0;

        for (idx, code) in code_lines.iter().enumerate() {
            let trimmed = code.trim();
            if skip_depth.is_none() && trimmed.contains("#[cfg(test)]") {
                pending_cfg_test = true;
            }
            let opens = code.bytes().filter(|&b| b == b'{').count() as i32;
            let closes = code.bytes().filter(|&b| b == b'}').count() as i32;

            if pending_cfg_test && skip_depth.is_none() {
                if trimmed.contains(';') && !trimmed.contains('{') {
                    pending_cfg_test = false;
                    depth += opens - closes;
                    continue;
                }
                if trimmed.contains('{') {
                    skip_depth = Some(depth);
                    pending_cfg_test = false;
                    depth += opens - closes;
                    if skip_depth.is_some_and(|sd| depth <= sd) {
                        skip_depth = None;
                    }
                    continue;
                }
                depth += opens - closes;
                continue;
            }
            if let Some(sd) = skip_depth {
                depth += opens - closes;
                if depth <= sd {
                    skip_depth = None;
                }
                continue;
            }
            depth += opens - closes;
            if code.contains(".unwrap(") || code.contains(".expect(") {
                let rel = path.strip_prefix(&src_root).unwrap_or(&path);
                let line_txt = raw_lines.get(idx).copied().unwrap_or("").trim();
                violations.push(format!("rust/src/{}:{}: {}", rel.display(), idx + 1, line_txt));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Production .unwrap()/.expect() regression detected:\n{}",
        violations.join("\n")
    );
}

// ============================================================================
// 11. Reproducible micro-benchmark (`cargo test --release perf_bench_hot_paths -- --ignored --nocapture`)
// ============================================================================

#[test]
#[ignore]
fn perf_bench_hot_paths() {
    use crate::web::observe::{diff_snapshots, read_stored_snapshot};
    use crate::web::state::{CheckpointData, MissionState, StoredSnapshot, TabRecord};
    use std::collections::{BTreeMap, HashMap};
    use std::time::Instant;

    let n_items = 5000usize;
    let iters = 30usize;
    let items: Vec<serde_json::Value> = (0..n_items)
        .map(|i| {
            json!({
                "id": format!("dom:{}", i + 1),
                "ref": format!("tok1:{}", i + 1),
                "role": if i % 5 == 0 { "button" } else { "StaticText" },
                "name": if i == n_items / 2 {
                    "Enviar Pedido Principal".to_string()
                } else {
                    format!("Elemento de interface numero {i} na tabela")
                },
                "actionable": i % 5 == 0,
            })
        })
        .collect();
    let mut items2 = items.clone();
    for idx in [10, 100, 500, 1000, 2000] {
        if let Some(v) = items2.get_mut(idx) {
            v["name"] = json!(format!("Alterado {idx}"));
        }
    }
    items2.push(json!({
        "id": "dom:999999",
        "ref": "tok2:999999",
        "role": "button",
        "name": "Novo botao",
        "actionable": true,
    }));

    let snap1 = StoredSnapshot {
        token: "tok1".into(),
        url: "https://example.com/app".into(),
        frame_id: "F1".into(),
        items,
        refs: HashMap::new(),
    };
    let snap2 = StoredSnapshot {
        token: "tok2".into(),
        url: "https://example.com/app".into(),
        frame_id: "F1".into(),
        items: items2,
        refs: HashMap::new(),
    };

    let mut tabs = BTreeMap::new();
    tabs.insert(
        "tab1".into(),
        TabRecord {
            snapshots: vec![snap1.clone()],
            latest_snapshot: Some("tok1".into()),
            ..Default::default()
        },
    );
    let state = MissionState {
        browser: "ws://127.0.0.1:19001/devtools/browser/test".into(),
        tabs,
        ..Default::default()
    };

    let t0 = Instant::now();
    let args_empty = json!({ "offset": 0, "limit": 160 });
    for _ in 0..iters {
        let r = read_stored_snapshot(&state, "tab1", &args_empty).unwrap();
        std::hint::black_box(r);
    }
    let read_empty_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    let t1 = Instant::now();
    let args_query = json!({ "query": "enviar pedido", "offset": 0, "limit": 160 });
    for _ in 0..iters {
        let r = read_stored_snapshot(&state, "tab1", &args_query).unwrap();
        std::hint::black_box(r);
    }
    let read_query_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    let t2 = Instant::now();
    for _ in 0..iters {
        let r = diff_snapshots(&snap1, &snap2, "");
        std::hint::black_box(r);
    }
    let diff_ms = t2.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    // Seed 6 missions x 3 snapshots x 800 items (exact same dataset as baseline)
    let (root, paths) = temp_paths("perf-missions");
    let dir = paths.bench_state("cofre").join("web-missions");
    fs::create_dir_all(&dir).unwrap();
    let now = crate::config::unix_now();
    let m_items: Vec<serde_json::Value> = (0..800)
        .map(|i| {
            json!({
                "id": format!("dom:{}", i + 1),
                "ref": format!("tok:{}", i + 1),
                "role": "button",
                "name": format!("Item de menu {i}"),
                "actionable": true,
            })
        })
        .collect();
    let m_snap = StoredSnapshot {
        token: "tok".into(),
        url: "https://example.com".into(),
        frame_id: "F1".into(),
        items: m_items,
        refs: HashMap::new(),
    };
    for m in 0..6 {
        let mut mtabs = BTreeMap::new();
        mtabs.insert(
            format!("T{m}A"),
            TabRecord {
                checkpoint: if m % 2 == 0 {
                    Some(CheckpointData {
                        reason: "aguardando revisao".into(),
                        next_step: "clicar aprovar".into(),
                        at: now,
                    })
                } else {
                    None
                },
                snapshots: vec![m_snap.clone(), m_snap.clone(), m_snap.clone()],
                latest_snapshot: Some("tok".into()),
                ..Default::default()
            },
        );
        let mst = MissionState {
            browser: "ws://127.0.0.1:19001/devtools/browser/test".into(),
            tabs: mtabs,
            preserved_checkpoints: vec![],
            last_action: Some("observe".into()),
            last_updated: now,
        };
        fs::write(
            dir.join(format!("missao-{m}.json")),
            serde_json::to_vec(&mst).unwrap(),
        )
        .unwrap();
    }
    let _ = crate::web::bench_mission_snapshot(&paths, "cofre");
    let iters_m = 20usize;
    let tm = Instant::now();
    for _ in 0..iters_m {
        let pair = crate::web::bench_mission_snapshot(&paths, "cofre");
        std::hint::black_box(pair);
    }
    let bar_missions_single_ms = tm.elapsed().as_secs_f64() * 1000.0 / iters_m as f64;
    let tm2 = Instant::now();
    for _ in 0..iters_m {
        let s = crate::web::live_mission_summaries(&paths, "cofre");
        let p = crate::web::pending_checkpoints(&paths, "cofre");
        std::hint::black_box((s, p));
    }
    let bar_missions_pair_ms = tm2.elapsed().as_secs_f64() * 1000.0 / iters_m as f64;
    let _ = fs::remove_dir_all(root);

    let tt = Instant::now();
    for _ in 0..10_000 {
        for c in 1..=4 {
            let r = crate::web::compute_tile_rects(2732, 1110, c);
            std::hint::black_box(r);
        }
    }
    let tile_10k_ms = tt.elapsed().as_secs_f64() * 1000.0;

    println!("BENCH read_stored_snapshot(5000, empty):   {read_empty_ms:.3} ms/op");
    println!("BENCH read_stored_snapshot(5000, query):   {read_query_ms:.3} ms/op");
    println!("BENCH diff_snapshots(5000):                {diff_ms:.3} ms/op");
    println!("BENCH bar_mission_scan_single(6x3x800):    {bar_missions_single_ms:.3} ms/op");
    println!("BENCH bar_mission_scan_2calls(6x3x800):    {bar_missions_pair_ms:.3} ms/op");
    println!("BENCH compute_tile_rects(40k calls):       {tile_10k_ms:.3} ms");
}
