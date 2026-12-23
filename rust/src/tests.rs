use crate::config::{BenchConfig, LayoutMode, Paths, normalize_name, parse_legacy_workspaces, resolve_layout, validate_name};
use crate::cua::guard::{filter_cua_catalog, guard_cua_request, normalize_cua_request};
use crate::hypr::{HyprEvent, parse_event_line};
use crate::profiles::{ProfileCatalog, gc_sessions, provide_bench_profile};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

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
fn doctor_checks_the_named_bench_with_and_without_the_views_supervisor() {
    use crate::bench::doctor_layout;

    let (root, paths) = temp_paths("doctor-layout");
    let monitors = vec![("DP-1".into(), 1920, 1080, "Monitor".into())];
    let mut cfg = BenchConfig {
        station: Some(9),
        ..Default::default()
    };
    let supervisor = json!(resolve_layout(&paths, &cfg, &monitors));
    cfg.station = Some(8);
    cfg.bench_stations.insert("example".into(), 7);

    for (snapshot, default_station) in [(Some(supervisor), 9), (None, 8), (Some(json!({})), 8)] {
        let other = doctor_layout(&paths, &cfg, "other", snapshot.clone(), &monitors);
        assert_eq!(other.station, Some(default_station));
        let own = doctor_layout(&paths, &cfg, "example", snapshot, &monitors);
        assert_eq!(own.station, Some(7));
        assert!(own.contains(7));
        assert!(!own.contains(default_station as i32));
    }
    let _ = fs::remove_dir_all(root);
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
fn single_monitor_overrides_follow_station_map_before_monitor_filtering() {
    use crate::config::resolve_layout_for_bench;

    let (root, paths) = temp_paths("single-monitor");
    let cfg: BenchConfig = toml::from_str(r#"
station = 9
[bench_stations]
dailywork-campanhas = 7
dailywork-netally = 6
[single_monitor_bench_stations]
dailywork-campanhas = 8
dailywork-navegacao = 8
[station_monitors]
7 = ["HDMI-A-1"]
"#).unwrap();
    let dir = root.join("state/omarchy/station");
    fs::create_dir_all(&dir).unwrap();
    for n in [3, 1, 2, 1, 3] {
        let outputs = &["HDMI-A-1", "DP-1", "DP-3"][..n];
        let map = json!({ "mapping": { "outputs": outputs } });
        fs::write(dir.join("workspace-map.json"), map.to_string()).unwrap();
        let default = resolve_layout(&paths, &cfg, &[]);
        let layout = |name| resolve_layout_for_bench(&paths, &cfg, name, &default, &[]);
        let campaigns = layout("dailywork-campanhas");
        assert_eq!(campaigns.workspaces, vec![if n == 1 { 8 } else { 6 * n as i32 + 1 }]);
        let navigation = layout("dailywork-navegacao");
        if n == 1 {
            assert_eq!(navigation.workspaces, vec![8]);
        } else {
            assert_eq!(navigation, default);
        }
        assert_eq!(layout("cofre"), default);
        assert_eq!(layout("dailywork-netally").station, Some(6));
    }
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

#[test]
fn idle_stop_never_touches_shared_or_always_open_benches() {
    let cfg: BenchConfig = toml::from_str(
        r#"
always_open = ["dailywork-netally"]
never_stop = ["dailywork-campanhas"]
stop_idle_seconds = 1800
"#,
    )
    .unwrap();
    assert_eq!(cfg.stop_idle_seconds, Some(1800));
    assert!(!crate::bench::may_stop_when_idle(&cfg, "cofre"));
    assert!(!crate::bench::may_stop_when_idle(&cfg, "padrao"));
    assert!(!crate::bench::may_stop_when_idle(&cfg, "dailywork-campanhas"));
    assert!(!crate::bench::may_stop_when_idle(&cfg, "dailywork-netally"));
    assert!(crate::bench::may_stop_when_idle(&cfg, "napassarela-shein"));
    // Default config keeps the old behaviour: nothing stops completely.
    let (root, paths) = temp_paths("stopidle");
    let default_cfg = BenchConfig::default();
    assert!(default_cfg.stop_idle_seconds.is_none());
    assert!(!crate::bench::should_stop_idle(&paths, &default_cfg, "napassarela-shein", false));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn idle_stop_waits_for_activity_viewer_and_pending_work() {
    let (root, paths) = temp_paths("stopgate");
    let cfg = BenchConfig {
        stop_idle_seconds: Some(1800),
        ..Default::default()
    };
    let name = "napassarela-teste";
    let rt = paths.bench_runtime(name);
    fs::create_dir_all(&rt).unwrap();
    let now = crate::config::unix_now();
    fs::write(rt.join("last_activity"), format!("{}\n", now - 600.0)).unwrap();
    assert!(!crate::bench::should_stop_idle(&paths, &cfg, name, false), "10 min de pausa não basta");
    fs::write(rt.join("last_activity"), format!("{}\n", now - 3600.0)).unwrap();
    assert!(crate::bench::should_stop_idle(&paths, &cfg, name, false));
    assert!(!crate::bench::should_stop_idle(&paths, &cfg, name, true), "viewer aberto segura a bancada");
    fs::write(rt.join("human-coop"), b"").unwrap();
    assert!(!crate::bench::should_stop_idle(&paths, &cfg, name, false), "humano junto segura a bancada");
    fs::remove_file(rt.join("human-coop")).unwrap();
    let missions = paths.bench_state(name).join("web-missions");
    fs::create_dir_all(&missions).unwrap();
    fs::write(
        missions.join("m.json"),
        serde_json::to_vec(&json!({
            "tabs": { "T1": { "checkpoint": { "reason": "r", "next_step": "n", "at": now - 60.0 } } }
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(!crate::bench::should_stop_idle(&paths, &cfg, name, false), "checkpoint pendente segura a bancada");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn counts_established_cdp_clients_from_proc_net_tcp() {
    let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:4A88 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
   1: 0100007F:D5D2 0100007F:4A88 01 00000000:00000000 00:00000000 00000000  1000        0 2 1\n\
   2: 0100007F:4A88 0100007F:D5D2 01 00000000:00000000 00:00000000 00000000  1000        0 3 1\n\
   3: 0100007F:D5D4 0100007F:4A88 06 00000000:00000000 00:00000000 00000000  1000        0 4 1\n";
    // 0x4A88 = 19080: one live client; the listener, the server side and TIME_WAIT do not count.
    assert_eq!(crate::bench::count_established_to(table, 19080), 1);
    assert_eq!(crate::bench::count_established_to(table, 19082), 0);
}

#[test]
fn remote_benches_route_by_config_and_reject_option_like_hosts() {
    let mut cfg = BenchConfig::default();
    cfg.remote_benches.insert("napassarela-temu".into(), "pc-isa".into());
    cfg.remote_benches.insert("evil".into(), "-oProxyCommand=x".into());
    assert_eq!(crate::remote::remote_host(&cfg, "napassarela-temu").as_deref(), Some("pc-isa"));
    assert_eq!(crate::remote::remote_host(&cfg, "napassarela-mercadolivre"), None);
    assert_eq!(crate::remote::remote_host(&cfg, "evil"), None);
    let parsed: BenchConfig = toml::from_str("[remote_benches]\nnapassarela-temu = \"pc-isa\"\n").unwrap();
    assert_eq!(parsed.remote_benches.get("napassarela-temu").map(String::as_str), Some("pc-isa"));
    assert!(!parsed.no_viewers);
}

#[test]
fn remote_tunnel_port_skips_reserved_and_busy_ports() {
    let reserved = [crate::remote::TUNNEL_PORT_FIRST];
    let busy = crate::remote::TUNNEL_PORT_FIRST + 1;
    let p = crate::remote::pick_port(&reserved, |p| p != busy).unwrap();
    assert_eq!(p, crate::remote::TUNNEL_PORT_FIRST + 2);
}

#[test]
fn remote_snapshot_exposes_only_local_endpoints() {
    let mut snap = json!({
        "status": "conectado", "pid": 4242, "port": 19080,
        "browser_url": "http://127.0.0.1:19080",
        "webSocketDebuggerUrl": "ws://127.0.0.1:19080/devtools/browser/abc",
        "lives_in": "napassarela-temu", "prepared": true
    });
    let version = json!({ "webSocketDebuggerUrl": "ws://127.0.0.1:29100/devtools/browser/abc" });
    crate::remote::localize_snapshot(&mut snap, "pc-isa", Some((29100, &version)));
    assert_eq!(snap["port"], 29100);
    assert_eq!(snap["remote_port"], 19080);
    assert_eq!(snap["browser_url"], "http://127.0.0.1:29100");
    assert_eq!(snap["webSocketDebuggerUrl"], "ws://127.0.0.1:29100/devtools/browser/abc");
    assert!(snap.get("pid").is_none(), "remote PID must never look like a local one");
    assert_eq!(snap["remote_pid"], 4242);
    assert_eq!(snap["lives_in"], "napassarela-temu");

    let mut closed = json!({ "status": "fechado", "pid": 7, "port": 19081 });
    crate::remote::localize_snapshot(&mut closed, "pc-isa", None);
    assert!(closed.get("port").is_none() && closed.get("browser_url").is_none());
}

#[test]
fn remote_web_argv_keeps_values_attached_and_quotes_shell() {
    let args = json!({
        "bench": "napassarela-temu", "mission": "m", "action": "fill",
        "tab": "T1", "ref": "e3", "text": "--não-é-opção 'x'", "keep_tabs": ["a", "b"],
        "timeout_ms": 5000, "marks": true
    });
    let argv = crate::remote::web_argv(&args);
    assert_eq!(&argv[..3], &["web", "--bench=napassarela-temu", "--mission=m"]);
    assert!(argv.contains(&"--text=--não-é-opção 'x'".to_string()));
    assert!(argv.contains(&"--keep-tab=a".to_string()) && argv.contains(&"--keep-tab=b".to_string()));
    assert!(argv.contains(&"--timeout-ms=5000".to_string()) && argv.contains(&"--marks".to_string()));
    assert_eq!(&argv[argv.len() - 2..], &["--", "fill"]);
    let cmd = crate::remote::remote_command(&argv);
    assert!(cmd.contains("'--text=--não-é-opção '\\''x'\\'''"));
}

#[test]
fn cdp_allow_origins_only_accepts_explicit_loopback_origins() {
    let arg = crate::bench::cdp_allow_origins_arg(&[
        "http://127.0.0.1:29100".into(),
        "*".into(),
        "http://evil.example:29100".into(),
        "http://127.0.0.1".into(),
        "http://localhost:29101".into(),
    ]);
    assert_eq!(arg.as_deref(), Some("--remote-allow-origins=http://127.0.0.1:29100,http://localhost:29101"));
    assert_eq!(crate::bench::cdp_allow_origins_arg(&["*".into()]), None);
}

#[test]
fn chromium_base_flags_enforces_memory_and_background_hygiene() {
    let argv = crate::bench::chromium_base_flags(19082);
    assert_eq!(argv[0], "chromium");
    assert!(argv.contains(&"--remote-debugging-port=19082".to_string()));
    assert!(argv.contains(&"--renderer-process-limit=8".to_string()));
    assert!(argv.contains(&"--disk-cache-size=67108864".to_string()));
    assert!(argv.contains(&"--js-flags=--max-old-space-size=1024".to_string()));
    assert!(argv.contains(&"--disable-background-networking".to_string()));
    assert!(argv.contains(&"--disable-component-update".to_string()));
    assert!(argv.contains(&"--disable-sync".to_string()));
}

#[test]
fn visible_work_parsers_distinguish_blue_standby_from_real_pages_and_apps() {
    use crate::bench::{
        cdp_targets_have_active_page, extract_xprop_title, is_chromium_wm_class,
        is_standby_window_title, parse_xprop_client_list,
    };

    // Empty / standby-only CDP targets -> no active page
    assert!(!cdp_targets_have_active_page(&json!([])));
    assert!(!cdp_targets_have_active_page(&json!([
        { "type": "page", "url": "file:///home/lho/.agents/desktop/sessions/google-ultra/standby.html" },
        { "type": "page", "url": "about:blank" },
        { "type": "service_worker", "url": "https://example.com/sw.js" }
    ])));
    // Any real page URL -> active
    assert!(cdp_targets_have_active_page(&json!([
        { "type": "page", "url": "file:///home/lho/.agents/desktop/sessions/cofre/standby.html" },
        { "type": "page", "url": "https://vendedores.mercadolivre.com.br/anuncios" }
    ])));

    // X11 _NET_CLIENT_LIST parsing
    assert!(parse_xprop_client_list("_NET_CLIENT_LIST(WINDOW): window id # ").is_empty());
    assert!(parse_xprop_client_list("_NET_CLIENT_LIST:  not found.").is_empty());
    assert!(parse_xprop_client_list("_NET_CLIENT_LIST(WINDOW): window id # 0x0").is_empty());
    assert_eq!(
        parse_xprop_client_list("_NET_CLIENT_LIST(WINDOW): window id # 0x200002, 0x200037"),
        vec!["0x200002".to_string(), "0x200037".to_string()]
    );

    // WM_CLASS and title classifiers
    let standby_xprop = concat!(
        "WM_CLASS(STRING) = \"chromium (/home/lho/.agents/desktop/sessions/google-ultra/chromium)\", \"Chromium\"\n",
        "_NET_WM_NAME(UTF8_STRING) = \"Bancada · google-ultra - Chromium\"\n"
    );
    assert!(is_chromium_wm_class(standby_xprop));
    assert_eq!(
        extract_xprop_title(standby_xprop).as_deref(),
        Some("Bancada · google-ultra - Chromium")
    );
    assert!(is_standby_window_title("Bancada · google-ultra - Chromium"));
    assert!(is_standby_window_title("New Tab - Chromium"));
    assert!(!is_standby_window_title("Alterar anúncio - Chromium"));

    let game_xprop = concat!(
        "WM_CLASS(STRING) = \"combo\", \"Combo\"\n",
        "_NET_WM_NAME(UTF8_STRING) = \"Combo\"\n"
    );
    assert!(!is_chromium_wm_class(game_xprop));
}

#[test]
fn viewer_policy_shows_only_active_visible_work_or_explicit_human_open() {
    use crate::views::{ViewerNeed, should_show_viewer};

    // Empty desktop or blue standby page: NEVER open, even with recent activity or idle CDP socket.
    assert!(!should_show_viewer(&ViewerNeed {
        has_visible_work: false,
        recent_activity: true,
        cdp_clients: 3,
        has_pending_checkpoint: true,
        heavy_active: true,
        ..Default::default()
    }));

    // Real visible work + recent activity / CDP / pending / heavy -> SHOW
    assert!(should_show_viewer(&ViewerNeed {
        has_visible_work: true,
        recent_activity: true,
        ..Default::default()
    }));
    assert!(should_show_viewer(&ViewerNeed {
        has_visible_work: true,
        cdp_clients: 1,
        ..Default::default()
    }));
    assert!(should_show_viewer(&ViewerNeed {
        has_visible_work: true,
        has_pending_checkpoint: true,
        ..Default::default()
    }));
    assert!(should_show_viewer(&ViewerNeed {
        has_visible_work: true,
        heavy_active: true,
        ..Default::default()
    }));

    // Real visible work left completely idle with nothing holding it -> PARK
    assert!(!should_show_viewer(&ViewerNeed {
        has_visible_work: true,
        recent_activity: false,
        cdp_clients: 0,
        has_pending_checkpoint: false,
        heavy_active: false,
        ..Default::default()
    }));

    // Explicit human open / peek / human control -> SHOW even if bench is currently empty
    assert!(should_show_viewer(&ViewerNeed {
        peeked: true,
        has_visible_work: false,
        ..Default::default()
    }));
    assert!(should_show_viewer(&ViewerNeed {
        human_or_coop: true,
        has_visible_work: false,
        ..Default::default()
    }));
    assert!(should_show_viewer(&ViewerNeed {
        human_opened_recently: true,
        has_visible_work: false,
        ..Default::default()
    }));

    // Host with no_viewers -> NEVER open
    assert!(!should_show_viewer(&ViewerNeed {
        no_viewers: true,
        peeked: true,
        has_visible_work: true,
        recent_activity: true,
        ..Default::default()
    }));
}

#[test]
fn combo_only_reserves_its_tv_until_the_session_ends() {
    use crate::views::combo_reserves_output;

    let (root, paths) = temp_paths("combo-tv");
    let dir = root.join("runtime/tv-gaming");
    fs::create_dir_all(&dir).unwrap();
    let active = dir.join("active");
    let connector = dir.join("tv-output");
    fs::write(&connector, "HDMI-A-1\n").unwrap();
    let tv = Some("HDMI-A-1");
    assert!(!combo_reserves_output(&paths, tv));

    fs::write(&active, "3840x2160@60.00\n").unwrap();
    assert!(combo_reserves_output(&paths, tv));
    assert!(combo_reserves_output(&paths, None));
    assert!(!combo_reserves_output(&paths, Some("DP-3")));

    fs::write(&connector, "HDMI-A-2\n").unwrap();
    assert!(!combo_reserves_output(&paths, tv));
    assert!(combo_reserves_output(&paths, Some("HDMI-A-2")));
    fs::write(&active, "monitor\nDP-3\n6\n").unwrap();
    assert!(!combo_reserves_output(&paths, Some("HDMI-A-2")));
    assert!(!combo_reserves_output(&paths, Some("DP-3")));

    fs::remove_file(active).unwrap();
    assert!(!combo_reserves_output(&paths, Some("HDMI-A-2")));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rescue_only_acts_on_a_child_held_for_long() {
    use crate::rescue::{overdue, parse_status};

    let zombie = "Name:\tchromium\nState:\tZ (zombie)\nPPid:\t7256\nTracerPid:\t7243\n";
    assert_eq!(parse_status(zombie), Some(("chromium".into(), 'Z', 7243)));
    assert_eq!(parse_status("Name:\tx\n"), None);

    let mut seen = HashMap::new();
    let t = Instant::now();
    let after = |s| t + Duration::from_secs(s);
    assert!(overdue(&mut seen, &[(1, 2)], t).is_empty());
    assert!(overdue(&mut seen, &[(1, 2)], after(3)).is_empty());
    assert_eq!(overdue(&mut seen, &[(1, 2), (5, 6)], after(6)), [(1, 2)]);
    // A report that finished on its own starts from zero if the pair ever returns.
    assert!(overdue(&mut seen, &[], after(7)).is_empty());
    assert!(overdue(&mut seen, &[(1, 2)], after(8)).is_empty());
}

#[test]
fn a_mute_browser_is_asked_only_once() {
    use crate::bench::cdp_targets_unless_mute;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let t = Instant::now();
    assert!(cdp_targets_unless_mute(port).is_none());
    assert!(t.elapsed() >= Duration::from_secs(2), "first read waits for the browser");
    let t = Instant::now();
    assert!(cdp_targets_unless_mute(port).is_none());
    assert!(t.elapsed() < Duration::from_millis(200), "second read must not wait");
}

#[test]
fn mission_files_are_reread_only_when_they_change() {
    use crate::web::pending_checkpoints;

    let (root, paths) = temp_paths("missoes");
    let dir = paths.bench_state("cofre").join("web-missions");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("m1.json");
    let write = |reason: &str| {
        let cp = json!({ "mission": "m1", "tab": "T", "reason": reason, "next_step": "x", "at": crate::config::unix_now() });
        fs::write(&file, json!({ "preserved_checkpoints": [cp] }).to_string()).unwrap();
    };
    let reasons = || pending_checkpoints(&paths, "cofre").into_iter().map(|c| c.reason).collect::<Vec<_>>();

    write("espera");
    assert_eq!(reasons(), ["espera"]);
    assert_eq!(reasons(), ["espera"]);
    write("resposta do cliente");
    assert_eq!(reasons(), ["resposta do cliente"]);
    fs::write(dir.join("ruim.json"), "{").unwrap();
    assert_eq!(reasons(), ["resposta do cliente"]);
    fs::remove_file(&file).unwrap();
    assert!(reasons().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_shared_bench_runs_window_tools_and_nothing_else() {
    use crate::shared::{changes_screen, refuse_program};
    let argv = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
    for blocked in [
        "node test.mjs",
        "bash -c true",
        "env A=1 node x.mjs",
        "chromium --headless",
        "/tmp/xdotool key a",
        "xdotool exec chromium",
        "xdotool behave 1 focus exec x",
        "xdotool /tmp/script",
    ] {
        assert!(refuse_program("cofre", &argv(blocked)).is_err(), "{blocked}");
    }
    for allowed in ["xdotool getwindowgeometry 5", "/usr/bin/import -window root a.png", "wmctrl -l"] {
        assert!(refuse_program("cofre", &argv(allowed)).is_ok(), "{allowed}");
        assert!(!changes_screen(&argv(allowed)), "{allowed}");
    }
    assert!(changes_screen(&argv("xdotool search --name x windowsize 1 2")));
    assert!(changes_screen(&argv("xclip -selection clipboard -in")));
    assert!(refuse_program("minha-bancada", &argv("node test.mjs")).is_ok());
}

#[test]
fn a_shared_bench_may_reopen_its_own_browser_only() {
    use crate::shared::is_own_browser;
    let argv = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
    let profile = std::path::Path::new("/b/cofre/chromium");
    assert!(is_own_browser(&argv("chromium --x --user-data-dir=/b/cofre/chromium about:blank"), profile));
    for other in [
        "chromium about:blank",
        "chromium --user-data-dir=/tmp/x",
        "chromium --headless --user-data-dir=/b/cofre/chromium",
        "chromium --user-data-dir=/b/cofre/chromium --user-data-dir=/tmp/x",
        "/tmp/chromium --user-data-dir=/b/cofre/chromium",
        "node --user-data-dir=/b/cofre/chromium",
    ] {
        assert!(!is_own_browser(&argv(other), profile), "{other}");
    }
}

#[test]
fn the_turn_belongs_to_one_agent_until_it_lapses() {
    use crate::shared::claim;
    let first = claim(None, "claude:1", "click", 100.0).unwrap();
    assert_eq!(claim(Some(first.clone()), "codex:2", "click", 101.0).unwrap_err().holder, "claude:1");
    assert!(claim(Some(first.clone()), "claude:1", "drag", 101.0).unwrap().until > first.until);
    assert_eq!(claim(Some(first), "codex:2", "click", 200.0).unwrap().holder, "codex:2");
}

#[test]
fn memory_is_tight_when_little_is_free_or_everything_stalls() {
    use crate::shared::memory_tight;
    let free = |gib: u64| format!("MemTotal: 1 kB\nMemAvailable:   {} kB\n", gib * 1024 * 1024);
    let psi = |v: &str| format!("some avg10=90.00 avg60=1\nfull avg10={v} avg60=1\n");
    assert!(!memory_tight(&free(20), &psi("2.00"), 6));
    assert!(memory_tight(&free(3), &psi("0.00"), 6));
    assert!(memory_tight(&free(20), &psi("35.10"), 6));
}

#[test]
fn only_abandoned_tabs_are_closed() {
    use crate::web::idle_tab_ids;
    let state = r#"{"last_updated": 100.0, "tabs": {
        "velha": {}, "pendente": {"checkpoint": {"reason":"r","next_step":"n","at":1.0}},
        "fixa": {}, "sumiu": {}}}"#;
    let live: HashMap<String, String> = [
        ("velha", "https://a.example/x"),
        ("pendente", "https://b.example/"),
        ("fixa", "https://web.whatsapp.com/"),
    ]
    .into_iter()
    .map(|(t, u)| (t.to_string(), u.to_string()))
    .collect();
    let keep = vec!["https://web.whatsapp.com".to_string()];
    assert_eq!(idle_tab_ids(state, 20_000.0, 10_800.0, &live, &keep), vec!["velha".to_string()]);
    assert!(idle_tab_ids(state, 200.0, 10_800.0, &live, &keep).is_empty());
}

#[test]
fn the_browser_is_identified_from_its_endpoint_file_alone() {
    use crate::bench::endpoint_ws_url;
    assert_eq!(
        endpoint_ws_url("19081\n/devtools/browser/abc\n").as_deref(),
        Some("ws://127.0.0.1:19081/devtools/browser/abc")
    );
    assert!(endpoint_ws_url("19081\n").is_none());
    assert!(endpoint_ws_url("x\n/devtools/browser/abc").is_none());
}
