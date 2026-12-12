# DECISIONS

Kararlar `- [Faz N] Konu: karar — gerekçe` biçiminde; açık işler `TODO(Faz N)` ile işaretlenir.

- [Faz 0] Crate düzeni: `src/lib.rs` (tüm modüller) + ince `src/main.rs` — `tests/visual.rs` gibi entegrasyon testleri `ui::layout_a::compute`'a ancak kütüphane crate'i üzerinden erişebilir. Her iki dosyada `#![deny(unsafe_code)]`; yalnız `mod sys` `#[allow(unsafe_code)]`.
- [Faz 0] Edition 2021: 2024'te `std::env::set_var` unsafe olduğundan testlerde `LOREM_HOME` ayarı `sys` dışına unsafe sızdırırdı.
- [Faz 0] `windows` crate'i `=0.58.0` sabitlendi — yerel önbellekte mevcut ve API'si doğrulandı; sürüm yükseltmesi bilinçli bir değişiklik olarak ele alınmalı.
- [Faz 0] Bağımlılık sürümleri: symphonia 0.5.5 (0.6 API'si farklı), lofty 0.21, rusqlite 0.43 (bundled, FTS5 açık), rubato 0.15, ebur128 0.1, toml 0.8.
- [Faz 0] Ek modüller: `src/geom.rs` (Rect/Color, sys ve ui ortak), `src/util/` (logger ve küçük yardımcılar) — README §5.2'de yer almayan ama özellik eklemeyen yardımcı modüller.
- [Faz 0] Pencere mesajları tek bir dağıtıcı (dispatcher) closure'a çevrilir; Win32'nin eşzamanlı gönderdiği mesajlar (SetWindowPos → WM_SIZE vb.) yeniden giriş sırasında kuyruğa alınır ve dış işleyici dönünce teslim edilir. Modal işlemler (dosya diyalogları) `window::defer` ile mesaj döngüsü seviyesinde çalışır.
- [Faz 0] Varsayılan pencere boyutu istemci alanı olarak uygulanır: 1280×769 istemci (+31 px DWM başlık çubuğu = 1280×800), minimum 800×469 istemci; dış boyut `AdjustWindowRectExForDpi` ile hesaplanır.
- [Faz 0] Render hedefleri her zaman 96 DPI ile oluşturulur (1 DIP = 1 fiziksel piksel); UI ölçüleri `geom::px` ile ölçeklenip tam piksele yuvarlanır, böylece 1 px çizgiler her ölçekte 1 fiziksel pikselde kalır.
- [Faz 0] Tek satırlı EDIT'te Enter/Tab/Esc/Ctrl+Backspace karakterleri ve `WM_SYSCHAR`/`SC_KEYMENU` yutulur — aksi halde Windows uyarı sesi çalar (sessizlik şartı ve native his).
- [Faz 0] Uygulama ikonu `.ico` içinde PNG sıkıştırmalı 7 boyut (16…256) olarak paketlenir; build.rs ikon yoksa yalnızca önyükleme için 16 px yer tutucu üretir.
- [Faz 0] Ses çıkışı geliştirme sırasında asla duyulabilir ses üretmez: testler null çıkış kullanır, `LOREM_NULL_OUTPUT=1` ortam değişkeni uygulamayı WASAPI açmadan çalıştırır (kullanıcının ek isteği: "bilgisayarımda ses çalmadan").
