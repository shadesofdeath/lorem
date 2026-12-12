# PROGRESS

## Faz 0 — Repo, iskelet, araç zinciri — TAMAMLANDI
- Yapılanlar: Cargo workspace (`lorem` + `xtask`), `.cargo/config.toml` (üç MSVC hedefi için `+crt-static`, `cargo xtask` takma adı), release profili (fat LTO, `panic = "abort"`, strip), `res/lorem.manifest` (PerMonitorV2, Common Controls v6, UTF-8 code page, Win10/11, asInvoker), `res/lorem.rc` (ikon + manifest + Cargo sürümünden VERSIONINFO), `build.rs` (embed-resource), `cargo xtask icon` (logo WIC/Direct2D ile 16/20/24/32/48/64/256 px PNG → `res/lorem.ico`), GPL-3.0 tam metni (`LICENSE`), `THIRD_PARTY_LICENSES.md`, `sys` modülü (pencere sınıfları + yeniden girişe dayanıklı dağıtıcı, Direct2D/DirectWrite `Canvas`, WIC PNG kodlama/çözme, native EDIT sarmalayıcısı, COM/OLE, süreç yardımcıları), dosya logger'ı (`%APPDATA%\Lorem\logs\lorem.log`, 1 MiB döndürme), veri klasörü çözümleme (`LOREM_HOME` → `portable.txt` → `%APPDATA%`), `scripts/capture-window.ps1` (PrintWindow ile pencere yakalama).
- Testler: 5/5
- Derleme: x86_64 debug + release ✔, i686 debug ✔, aarch64: MSVC ARM64 CRT kütüphaneleri makinede yok (yönetici gerektirmeyen araç zinciri kurulumu sürüyor — bkz. DECISIONS).
- Snapshot'lar: boş pencere `PrintWindow` ile yakalandı ve incelendi (logo başlıkta, istemci alanı `#F0F0F0`); bu makinede ekran ölçeği %175.
- Açık TODO: aarch64 bağlama doğrulaması.
