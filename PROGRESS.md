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

## Faz 2 — Düzen A tam statik çizim — TAMAMLANDI
- Yapılanlar: menü çubuğu (hover/açık/mnemonic), toolbar (6 buton × normal/hover/basılı/devre dışı + klavye odağı, order combo, seekbar, ses ikonu + dB eğrili volume), side panel (kapak çerçevesi + "No album art", Properties: Metadata/Location/General grupları, çoklu seçimde «multiple values» ve toplanan süre/boyut, "No items selected"), A sekmeleri (pasif 21 px, aktif şerit çizgisini örter, hover), playlist (sütun başlığı + sıralama oku, grup başlığı + çizgi, satır durumları §7.6 tam tablo, çalan/duraklatıldı işareti, kuyruk numarası, odak dikdörtgeni noktalı/düz, boş playlist ipucu, 17 px scrollbar), durum çubuğu (sol/sağ metin, ilerleme metni, boyut tutamacı), `cargo xtask snapshots` (§20.4 matrisi), altın görüntü testi.
- Testler: 72/72 (65 birim + 6 düzen/piksel + 1 altın görüntü: 6 görüntü `tests/golden/`)
- Snapshot'lar: docs/snapshots/faz-2/*.png (33 adet, incelendi: A × light/dark × playing/paused/stopped, boş playlist, satır hover / çoklu seçim / odaklı-seçili değil / liste odakta değil, buton hover/basılı/devre dışı, combo/seek/menü/sekme/başlık hover, mnemonic, side 200/400, 800×469, ölçek 1.25/1.5/2.0). Menü/combo açık görüntüleri Faz 3'te (açılır menüler).
- Açık TODO: —
