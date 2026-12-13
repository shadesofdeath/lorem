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
- [Faz 0] ARM64: VS'nin ARM64 CRT kütüphaneleri resmi VS kanal manifestinden (`aka.ms/vs/18/stable/channel`, SHA-256 doğrulamalı) `tools/msvc-arm64`'e indirildi; derleme clang-cl + lld-link ile (`scripts/arm64-env.ps1`, dot-source edilir). Yönetici gerektiren Build Tools kurulumu yapılamadığı için en yakın kısıt uyumlu alternatif (§23.1).
- [Faz 1] Playlist scrollbar'ı (A, 17 px) sütun başlığının yanından başlar (Win32 ListView gibi: başlık sağdan 17 px dolgulu); ok butonu yok — §7.1 yalnızca iz/başparmak token'ı tanımlıyor, başparmak iki yandan 2 px boşluklu (B'nin 3 px'lik ince stiliyle tutarlı).
- [Faz 1] Grup başlığı çizgisi (A) metin kutusunun dikey ortasında; sekme metinleri görünür sekme alanında ortalanır (aktif sekme 2 px daha yüksek görünür).
- [Faz 1] Kontrast testi WCAG oranını bir ondalığa yuvarlayarak 4.5 ile karşılaştırır: README'nin sabit değeri beyaz/`#0078D7` = 4.499 (değer değiştirilmedi).
- [Faz 1] Demo fixture'daki kütüphane-dışı ek albümlere (Ek A yalnızca albüm listeler) 6'şar genel adlı parça ("Track N") verildi; dosya yolları sanal (`C:\Music\<Sanatçı>\<Albüm>\NN Başlık.ext`), boyut = bitrate × süre.
- [Faz 1] Yeni (fixture'sız) model `volume_db = -2.9` ile başlar (§17.1 örnek şemasındaki varsayılan).
- [Faz 1] Snapshot modu ek test bayrakları alır: `--fixture none`, `--side-width/--art-height/--lib-width/--right-width` (§20.4 splitter sınırları), `--lang`, `--alt` (mnemonic alt çizgileri).
- [Faz 2] Dar pencerede sütunların toplamı genişliği aşarsa (800×469'da) sağdaki sütunlar kırpılır; yatay kaydırma yok (README sabit genişlik veriyor, kullanıcı sütunları daraltabilir — Faz 5).
- [Faz 2] Properties ad sütunu 88 px (dolgu 0 6) sabit; "Bits per sample" üç noktayla kırpılır (§20.4 kontrol listesi kırpılan yerde üç nokta ister).
- [Faz 2] Altın görüntü karşılaştırması: kanal farkı > 2 olan piksel oranı ≤ %0.05 (yazılım WIC hedefi deterministik; tolerans sürücü/yuvarlama farkları için).
- [Faz 3] Giriş mimarisi: bütün etkileşim pencereden bağımsız `app::controller::Controller`'da (Model + UiState + Frame sahibi); olaylar `Effects` (kirli dikdörtgenler, yakalama, zamanlayıcılar, menüler, ipucu, platform komutları) döndürür, `gui.rs` yalnızca uygular — snapshot ve testler aynı kodu sürer (§20 "pencere ve snapshot aynı kod").
- [Faz 3] Açılır menüler kendi popup pencerelerimiz (`WS_EX_NOACTIVATE`, topmost, ana pencereye ait): menü açıkken ana pencere fareyi yakalar (Win32 menü döngüsü gibi), koordinatlar istemci alanında tutulur ve çalışma alanına sığdırılır; alt menü gecikmesi `SPI_GETMENUSHOWDELAY`, tıklama/klavye anında açar (§23.5).
- [Faz 3] Sağ tık: basışta satır seçili değilse seçilir, menü bırakınca imleç konumunda (sol üst köşe) açılır — Explorer davranışı.
- [Faz 3] Seçili bir satıra değiştiricisiz basış çoklu seçimi bırakmada daraltır (Faz 5 sürüklemesi için); grup başlığına tıklama grubu seçer (Ctrl ekler), boş liste alanına tıklama seçimi temizler — Explorer davranışı.
- [Faz 3] Klavye odağı sırası Tab ile liste → etkin toolbar butonları → order combo → liste; Esc ve fare tıklaması buton odağını bırakır. Ctrl+↑/↓ §6.1'de ses kısayolu olduğundan listede yalnız-odak hareketi Ctrl+PgUp/PgDn/Home/End ile yapılır.
- [Faz 3] Space: type-to-find tamponu (1 sn) etkinken aramaya eklenir, değilse Pause (§6.1). Type-to-find sıralama sütununda (yoksa Title) katlanmış önek eşleşmesi yapar, odaktan sonraki satırdan başlar.
- [Faz 3] Toolbar butonlarına ad ipucu (Stop, Play, …) eklendi: §7.3 ipucu stili, 500 ms — ikon-only Win32 toolbar varsayılanı (§23.5).
- [Faz 3] Çalma bu fazda yalnızca model geçişi (durum, çalan öğe, kuyruk, order); ses motoru Faz 4'te aynı `app::playback` fonksiyonlarının arkasına bağlanır. Diyalog açan komutlar kendi fazlarına kadar `Effects.platform` üzerinden işlemsiz geçer.
- [Faz 3] `WM_SYSCHAR` Alt+harf menü çubuğunu açar ve 0 döndürür (bip yok); Alt+Space sistem menüsü için `DefWindowProc`'a bırakılır.
- [Faz 3] New playlist (şerit boşluğuna çift tık / Ctrl+N) sekme etkileşimi için şimdi uygulandı; yeniden adlandırma, kapatma, sekme/sütun sürükleme, sütun genişliği ve sıralama §15 kapsamında Faz 5'te.
- [Faz 3] Altın görüntülere `a-light-menu-file` ve `a-dark-context` eklendi (mevcut 6 görüntü yeniden üretilmeden eşleşti).
