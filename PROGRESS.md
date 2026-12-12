# PROGRESS

## Faz 0 — Repo, iskelet, araç zinciri — TAMAMLANDI
- Yapılanlar: Cargo workspace (`lorem` + `xtask`), `.cargo/config.toml` (üç MSVC hedefi için `+crt-static`, `cargo xtask` takma adı), release profili (fat LTO, `panic = "abort"`, strip), `res/lorem.manifest` (PerMonitorV2, Common Controls v6, UTF-8 code page, Win10/11, asInvoker), `res/lorem.rc` (ikon + manifest + Cargo sürümünden VERSIONINFO), `build.rs` (embed-resource), `cargo xtask icon` (logo WIC/Direct2D ile 16/20/24/32/48/64/256 px PNG → `res/lorem.ico`), GPL-3.0 tam metni (`LICENSE`), `THIRD_PARTY_LICENSES.md`, `sys` modülü (pencere sınıfları + yeniden girişe dayanıklı dağıtıcı, Direct2D/DirectWrite `Canvas`, WIC PNG kodlama/çözme, native EDIT sarmalayıcısı, COM/OLE, süreç yardımcıları), dosya logger'ı (`%APPDATA%\Lorem\logs\lorem.log`, 1 MiB döndürme), veri klasörü çözümleme (`LOREM_HOME` → `portable.txt` → `%APPDATA%`), `scripts/capture-window.ps1` (PrintWindow ile pencere yakalama).
- Testler: 5/5
- Derleme: x86_64 debug + release ✔, i686 debug ✔, aarch64 release ✔ (`scripts/arm64-env.ps1` + `tools/msvc-arm64`; PE makine kodu 0xAA64, statik CRT, çalıştırma testi bu makinede yapılamaz — §21.2).
- Snapshot'lar: boş pencere `PrintWindow` ile yakalandı ve incelendi (logo başlıkta, istemci alanı `#F0F0F0`); bu makinede ekran ölçeği %175.
- Açık TODO: —

## Faz 1 — Pencere, renderer, tema, DPI, snapshot, fixture, düzen A — TAMAMLANDI
- Yapılanlar: §7.1 tema token'ları (light/dark, vurgu `COLOR_HIGHLIGHT` + yedek `#0078D7`), tema çözümleme (Follow system: `AppsUseLightTheme`, `WM_SETTINGCHANGE "ImmersiveColorSet"` ile anında), DWM koyu başlık + `caption` rengi, PerMonitorV2 DPI ölçeği (`WM_DPICHANGED` → font önbelleği temizlenir, düzen yeniden hesaplanır), saf düzen fonksiyonları (`ui::layout` krom/toolbar/durum çubuğu, `ui::layout_a::compute`), ortak çizim kodu (`ui::paint`) — pencere ve snapshot aynı kodu kullanır, `--snapshot` modu (§20.2 bütün seçenekleri ayrıştırılır; WIC bitmap → PNG), Ek A demo fixture'ı (5 albüm / 46 sanal parça, 4 playlist, B ağacı için 11 ek albüm, soyut kapaklar, Ek B sözleri), playlist modeli (seçim/odak/çapa), grup başlığı konum hesabı (150.000 satırda aritmetik), format string motoru (alt ajan), metin yardımcıları (alt ajan), komut satırı ayrıştırıcı (§16 komutları), ARM64 çapraz derleme betiği.
- Testler: 71/71 (65 birim + 6 düzen/piksel testi `tests/visual.rs`: A 1280×769 ve 800×469 tam dikdörtgenler, splitter sınırları, 2.0 ölçek, A/light/playing pikselleri, A/dark/stopped pikselleri)
- Snapshot'lar: docs/snapshots/faz-1/*.png (incelendi: boş A çerçevesi light/dark, demo A/light/playing, gerçek pencere %175 DPI koyu tema)
- Açık TODO: —
