# Lorem — Otonom Geliştirme Talimatı

> Bu dosya, **Lorem** müzik çaları sıfırdan geliştirecek yapay zekâ ajanı için tek doğruluk kaynağıdır.
> Kullanıcı (Berkay) geliştirme boyunca **erişilemez**. Ajan hiçbir koşulda soru sormaz, onay beklemez, durmaz; bütün fazlar bitene kadar çalışır.
> Bu dosyayı değiştirme. İlerlemeyi `PROGRESS.md`, verdiğin kararları `DECISIONS.md` dosyasına yaz.

---

## 0. Çalışma sözleşmesi (önce bunu oku)

1. **Soru sorma.** Belirsiz bir nokta varsa bu dosyadaki karar kurallarına (§23) göre en makul seçimi yap, `DECISIONS.md`'ye tek satırla yaz (`- [Faz N] Konu: karar — gerekçe`) ve devam et.
2. **Durma.** Bir faz bitince hemen sonrakine geç. Kullanıcıya "devam edeyim mi?" diye sorma, özet verip bekleme.
3. **Takılma kuralı.** Bir iş üç farklı denemede çözülmezse: en basit çalışan sürümü yaz, eksik kısmı `DECISIONS.md`'ye `TODO(Faz N)` olarak kaydet, sonraki faza geç. Son fazda (§22, Faz 18) bütün TODO'lara geri dön.
4. **Her faz sonunda** sırasıyla: `cargo fmt --all` → `cargo clippy --all-targets -- -D warnings` → `cargo test --all` → `cargo build --release --target x86_64-pc-windows-msvc` → ilgili görsel snapshot'ları üret ve incele (§20) → `PROGRESS.md` güncelle → `git add -A && git commit -m "faz N: <özet>"`. Kırmızı test veya clippy uyarısıyla commit atma.
5. **Kapsam kilitli.** Bu dosyada olmayan özellik ekleme. Burada yazan her özelliği ekle.
6. **Push yok.** Sadece yerel commit. `git push` çalıştırma.
7. **Etkileşimli komut yok.** Kullanıcı girdisi isteyen hiçbir komut çalıştırma. Kurulumları sessiz parametrelerle yap (§21.1).
8. **Dosya sistemi sınırı.** Repo klasörü dışında sadece şuralara yazabilirsin: `%APPDATA%\Lorem`, `%LOCALAPPDATA%\Lorem`, `%TEMP%`. Testler `LOREM_HOME` ortam değişkeniyle geçici bir klasör kullanır; gerçek kullanıcı ayarlarına dokunmaz.
9. **Testlerde ağ yok.** Bütün HTTP istemcileri bir trait arkasındadır; testler sahte (mock) yanıt kullanır.
10. **Her görsel detayı gözle kontrol et.** Kullanıcının açık isteği: buton yerleşimi, ikonların duruşu, hizalama, boşluklar kusursuz olacak. Her arayüz değişikliğinden sonra PNG snapshot al, dosyayı aç ve §7'deki ölçülerle karşılaştır. Bulduğun her kaymayı düzelt, sonra yeniden al.

### `PROGRESS.md` biçimi
```
## Faz N — <ad> — TAMAMLANDI | DEVAM EDİYOR
- Yapılanlar: …
- Testler: <geçen/toplam>
- Snapshot'lar: docs/snapshots/faz-N/*.png (incelendi)
- RAM ölçümü (varsa): …
- Açık TODO: …
```

---

## 1. Ürün özeti

**Lorem**, Windows için Rust + Win32 + Direct2D/DirectWrite ile yazılmış, foobar2000'in tasarım anlayışını (yoğun, sade, işlevsel, "native Windows aracı" hissi) taşıyan **özgün** bir müzik çalardır. foobar2000'in adı, logosu, ikonları ve görselleri kullanılmaz; hiçbir yerde foobar2000'e atıf yapılmaz.

- Arayüz metinleri İngilizce; Türkçe çeviri dahil (§18).
- İki ana düzen: **Classic** (A) ve **Advanced** (B), `View › Layout` menüsünden anında değişir.
- İki tema: **Light** ve **Dark**, varsayılan olarak Windows temasını izler.
- Süs yok: blur, acrylic, gölge, gradyan, büyük yuvarlak köşe, kart tasarımı ve animasyon **kullanılmaz**. Bütün köşeler 0 px.

## 2. Kesinleşmiş kararlar

| Konu | Karar |
|---|---|
| Düzen | A Classic + B Advanced, `View › Layout` ile geçiş |
| Tema | Light + Dark, varsayılan "Follow system" |
| Hedef OS | Windows 10 1809+ ve Windows 11 |
| Mimari | x64, ARM64, x86 (32-bit) |
| Ajan ortamı | Windows'ta yerel: `cargo build/run/test` |
| Win32 crate | `windows` (windows-rs) |
| Ses çıkışı | WASAPI shared, WASAPI exclusive (bit-perfect), cihaz seçimi menüsü, cihaz değişince otomatik geçiş |
| Decoder | Symphonia + Media Foundation yedeği (+ §9'daki C kütüphaneleri) |
| Formatlar | FLAC, MP3, AAC/M4A, ALAC, Ogg Vorbis, Opus, WAV, AIFF, WavPack, APE, DSD (DSF/DFF → PCM), CUE sheet, internet radyosu (HTTP/Icecast) |
| Çalma | Gapless, ReplayGain okuma + tarayıcı (EBU R128), kuyruk, "Stop after current", kaldığı yerden devam, duraklat/durdur fade, crossfade, resampler (rubato), ekolayzer (ayrı pencere), oynatma hızı |
| Kütüphane | İzlenen klasörler + canlı izleme, Artist › Album ağacı, değiştirilebilir ağaç görünümü (Genre/Year/Folder), anlık arama, sorgu dili, otomatik playlist, album artist/derlemeler, çoklu değer etiket, çalma istatistiği, puanlama 1–5 |
| Etiket | Okuma + yazma + toplu düzenleme + dosya adından etiket |
| Kapak | Gömülü, klasördeki dosya, MusicBrainz + Cover Art Archive, disk önbelleği, dışa aktar/göm |
| Söz kaynakları | Gömülü etiket → yanındaki .lrc/.txt → LRCLIB (bu sırayla) |
| Söz paneli | Senkron satır, otomatik kaydırma, kelime bazlı vurgu, satıra tıklayınca atla, ofset ±0.5 sn, .lrc kaydet, etikete göm, elle arama diyaloğu, metin düzenleyici, önbellek, boyut/hizalama |
| Görselleştirme | **Yok.** B düzenindeki spektrum/peak şeridi kaldırıldı |
| Playlist | Sekme yönetimi, sürükle-bırak, undo/redo, sütundan sıralama, sütun özelleştirme, gruplama formatı, yazarak bul, kes/kopyala/yapıştır, Explorer'da göster, kayıp/kopya temizleme, M3U/M3U8/PLS |
| Entegrasyon | SMTC/medya tuşları, görev çubuğu butonları + ilerleme, tepsi ikonu, jump list, tek örnek, dosya ilişkilendirme + "Enqueue in Lorem", global kısayollar, Last.fm, ListenBrainz, Discord Rich Presence |
| Radyo | radio-browser.info API ile istasyon tarayıcı (kullanıcının ek isteği) |
| Ayarlar | Preferences penceresi + TOML config, `%APPDATA%\Lorem`, `portable.txt` ile taşınabilir mod, özelleştirilebilir kısayollar |
| İkonlar | Koda gömülü D2D geometrileri (§7.8) |
| Dağıtım | Taşınabilir zip (tek exe), Inno Setup kurulum, GitHub Releases + güncelleme kontrolü |
| Lisans | GPL-3.0-or-later |
| Ajan kuralları | Her faz commit, birim testleri, clippy + rustfmt, PROGRESS.md, DECISIONS.md, `unsafe` tek modülde |
| RAM | Boşta hedef 15 MB (kademeli bütçe §19) |
| Kütüphane ölçeği | 150.000 parçada akıcı |

## 3. Kapsam dışı

FFmpeg; skin sistemi; görselleştirme (spektrum, peak meter, osiloskop); WebView; Electron/web arayüz; HLS radyo akışları (listede işaretlenir, çalınmaz); podcast; video; CD okuma/ripleme; dönüştürücü; DLNA/UPnP; mobil eşleme; otomatik güncelleme kurulumu (sadece bildirim); CI (GitHub Actions); telemetri.

---

## 4. Teknoloji yığını ve bağımlılık politikası

**İzinli lisanslar:** MIT, Apache-2.0, BSD-2/3, ISC, Zlib, MPL-2.0, Unlicense, kamu malı. Hepsi GPL-3.0 ile uyumlu. Bunların dışında lisanslı hiçbir kod ekleme.

**Bağımlılık listesi (bunların dışına çıkma; zorunluysa `DECISIONS.md`'ye gerekçe yaz):**

| Crate | Amaç | Lisans |
|---|---|---|
| `windows` | Win32, COM, D2D, DWrite, WIC, WASAPI, MF, WinHTTP, Shell, WinRT (SMTC) | MIT/Apache |
| `symphonia` (özellikler: flac, mp3, aac, isomp4, alac, vorbis, ogg, wav, aiff, pcm, adpcm) | Decoder | MPL-2.0 |
| `lofty` | Etiket okuma/yazma | MIT/Apache |
| `rusqlite` (`bundled`) | Kütüphane veritabanı | MIT |
| `rubato` | Resampler | MIT |
| `ebur128` | ReplayGain tarayıcı (EBU R128) | MIT |
| `serde`, `serde_json`, `toml` | Config, API yanıtları | MIT/Apache |
| `cc` (build) | Vendored C/C++ kütüphaneleri | MIT/Apache |
| `embed-resource` (build) | `.rc` → ikon + manifest | MIT/Apache |

**Kullanılmayacaklar:** `tokio`/async runtime, `reqwest`/`ureq` (HTTP için WinHTTP), `image` (WIC kullan), GUI framework'leri, `anyhow` (kendi hata tipleri), log framework'leri (kendi küçük dosya logger'ın).

**Kendin yazacakların:** WinHTTP istemcisi, LRC ayrıştırıcı, CUE ayrıştırıcı, DSD → PCM dönüştürücü, sorgu dili, format string motoru, Discord IPC, MD5 (BCrypt API ile), FNV-1a hash, i18n.

**Vendored C/C++ (third_party/, `cc` ile statik):** libopus (BSD-3), WavPack (BSD-3), Monkey's Audio SDK. Monkey's Audio'nun lisans dosyasını oku: BSD/MIT benzeri ise kullan; değilse APE desteğini Media Foundation'la dene, olmazsa APE'yi kaldır ve `DECISIONS.md`'ye yaz. Her kütüphanenin LICENSE dosyasını `third_party/<ad>/` altında tut ve `THIRD_PARTY_LICENSES.md`'ye ekle.

## 5. Mimari

### 5.1 İş parçacıkları
| Thread | Görev | Öncelik |
|---|---|---|
| UI | Mesaj döngüsü, çizim, durum modeli | normal |
| Audio | Decode → DSP → WASAPI (event-driven), MMCSS "Pro Audio" | yüksek |
| Prefetch | Sıradaki parçayı önceden açma (gapless/crossfade) | normal |
| Library | Tarama + etiket okuma (havuz: `min(4, çekirdek−1)`), `THREAD_MODE_BACKGROUND_BEGIN` | düşük |
| Watcher | `ReadDirectoryChangesW` (overlapped), 2 sn debounce | düşük |
| Net | WinHTTP kuyruğu (söz, kapak, radyo, scrobble, güncelleme) | düşük |
| Art | WIC ile görüntü çözme + ölçekleme + disk önbelleği | düşük |
| Tag writer | Etiket yazma işleri | düşük |

İletişim: `std::sync::mpsc` kanalları; arka plan thread'leri işi bitirince `PostMessageW(hwnd, WM_APP + n)` ile UI'ı uyandırır. Paylaşılan durum için kilit yerine mesaj tercih et. UI thread asla disk/ağ beklemez.

### 5.2 Klasör yapısı
```
lorem/
  Cargo.toml            (workspace: lorem, xtask)
  build.rs              (embed-resource, C kütüphaneleri)
  res/ lorem.rc  lorem.manifest  lorem.ico
  src/
    main.rs             (#![deny(unsafe_code)])
    sys/                (TEK unsafe modülü: Win32/COM/D2D/DWrite/WIC/WASAPI/MF/WinHTTP/Shell/WinRT/C FFI güvenli sarmalayıcıları)
    app/                (AppState, komutlar, kısayol eşleme, undo)
    ui/                 (window, renderer, theme, tokens, layout_a, layout_b, icons, snapshot, widgets/*, dialogs/*)
    audio/              (engine, output, device, decoder/*, dsp/*)
    library/            (db, schema.sql, scan, watch, query, tree, stats)
    playlist/           (model, store, format, sort, undo, clipboard, dnd)
    tags/  art/  lyrics/  radio/  net/  integrations/  config/  i18n/
  third_party/          (opus, wavpack, mac + lisansları)
  locales/ en.toml  tr.toml
  tests/                (entegrasyon + görsel testler)  tests/fixtures/
  xtask/                (gen-fixtures, bench-library, package, icon)
  installer/lorem.iss
  scripts/ measure-ram.ps1  capture-window.ps1
  docs/snapshots/
  PROGRESS.md  DECISIONS.md  LICENSE  THIRD_PARTY_LICENSES.md
```
`src/main.rs` başında `#![deny(unsafe_code)]`; sadece `mod sys;` üzerinde `#[allow(unsafe_code)]`. Başka hiçbir modülde `unsafe` yok.

### 5.3 UI çerçevesi
- **Tek ana HWND**, bütün arayüz kendi hafif widget ağacımızla D2D üzerine çizilir: menü çubuğu, açılır menüler (kendi popup penceremiz), toolbar, combo, slider, sekmeler, playlist, ağaç, scrollbar, splitter, durum çubuğu, Preferences kontrolleri.
- **Native kontrol sadece metin girişi için:** `EDIT` (arama kutusu, sekme yeniden adlandırma, Preferences alanları, söz düzenleyici). Koyu temada `SetWindowTheme(edit, "DarkMode_CFD")` + `WM_CTLCOLOREDIT`.
- **Çizim:** önce `ID2D1HwndRenderTarget` dene. RAM ölçümünde (§19) GPU sürücüsü bütçeyi aşırıyorsa `D2D1_RENDER_TARGET_TYPE_SOFTWARE` ile karşılaştır, iyi olanı varsayılan yap, `--render=software|hardware` seçeneğini bırak, kararı `DECISIONS.md`'ye yaz.
- **Metin:** DirectWrite, ClearType (bütün metin arka planları opak), `DWRITE_WORD_WRAPPING_NO_WRAP`, karakter bazlı kırpma + üç nokta. Sayılarda tabular rakam (`tnum` özelliği).
- **Yeniden çizim:** sadece değişen bölgeyi geçersiz kıl. Animasyon yok. Çalarken saniyede en fazla 1 kez seekbar + durum çubuğu güncellenir; söz paneli sadece satır değişince. Pencere küçültülmüşse hiç çizim yapma.
- **DPI:** manifestte PerMonitorV2. Bütün ölçüler §7'de 96 DPI içindir; `GetDpiForWindow/96` ile çarp, tam piksele yuvarla. `WM_DPICHANGED`'de önerilen dikdörtgeni uygula, font ve ikonları yeniden oluştur. 1 px çizgiler her ölçekte 1 fiziksel piksel kalır.
- **Pencere:** varsayılan 1280×800, minimum 800×500 (`WM_GETMINMAXINFO`). Konum/boyut/maksimize durumu kaydedilir; ekran dışında kalırsa en yakın monitöre taşınır.
- **Koyu başlık çubuğu:** `DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE)` (öznitelik 20; 1809–1903'te 19). Windows 11'de ayrıca `DWMWA_CAPTION_COLOR` = `caption` token'ı.
- **Tema takibi:** `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`, `WM_SETTINGCHANGE` ("ImmersiveColorSet") ile anında değişir. Light temada vurgu rengi çalışma anında `GetSysColor(COLOR_HIGHLIGHT)`; yedek `#0078D7`.

---

## 6. Ortak davranış

### 6.1 Menü yapısı (her iki düzende aynı)
Kısayollar varsayılandır, Preferences'ta değiştirilebilir; menüde o anki kısayol gösterilir.

- **File:** Open… `Ctrl+O` · Add files… · Add folder… · Add location… `Ctrl+U` · — · New playlist `Ctrl+N` · Load playlist… · Save playlist… `Ctrl+S` · — · Preferences… `Ctrl+P` · — · Exit
- **Edit:** Undo `Ctrl+Z` · Redo `Ctrl+Y` · — · Cut `Ctrl+X` · Copy `Ctrl+C` · Paste `Ctrl+V` · — · Select all `Ctrl+A` · Invert selection · — · Remove `Del` · Crop · Remove dead items · Remove duplicates · — · Sort ▸ (By artist · By album · By title · By track number · By file path · Randomize · Reverse)
- **View:** Layout ▸ (Classic · Advanced) · Theme ▸ (Follow system · Light · Dark) · — · Lyrics `Ctrl+L` (A'da ayrı pencere, B'de paneli gösterir/gizler) · Status bar · Always on top
- **Playback:** Play · Pause `Space` · Stop · Previous `Ctrl+Left` · Next `Ctrl+Right` · Random · — · Order ▸ (Default · Repeat playlist · Repeat track · Shuffle) · — · Stop after current · Cursor follows playback · — · Speed ▸ (0.75× · 1.00× · 1.25× · 1.50× · Custom…) · Equalizer… `Ctrl+E` · — · Output device ▸ (Follow default · cihaz listesi) · Exclusive mode · — · Seek ▸ (Back 5 s `Alt+Left` · Forward 5 s `Alt+Right`)
- **Library:** Search… `Ctrl+F` · Radio browser… `Ctrl+R` · — · Rescan library · Configure folders… · — · ReplayGain ▸ (Scan as tracks · Scan as albums · Remove ReplayGain info) · Tagging ▸ (Auto track number · Format from file name…) · Lyrics ▸ (Search lyrics… · Save as .lrc · Embed in tags · Edit lyrics…)
- **Help:** Check for updates… · About Lorem

`Space`: yazarak bul tamponu boşken pause; tampon doluyken (son 1 sn içinde harf yazıldıysa) aranan metne boşluk ekler.
Diğer kısayollar: `Enter` odaklı satırı çal · `Ctrl+Q` kuyruğa ekle · `Alt+Enter` Properties · `F2` playlist'i yeniden adlandır · `Ctrl+W` playlist'i kapat · `Ctrl+Tab`/`Ctrl+Shift+Tab` sekme değiştir · `Ctrl+Up/Down` ses ±1 dB · `Ctrl+1…5` puan ver · `Ctrl+0` puanı sil. Global kısayollar varsayılan olarak boştur (çakışma olmasın); medya tuşları SMTC ile çalışır.

### 6.2 Toolbar (her iki düzende aynı)
Sırayla: Stop · Play · Pause · Previous · Next · Random · ayırıcı · playback order combo (Default, Repeat playlist, Repeat track, Shuffle) · ayırıcı · seekbar (kalan genişlik) · ayırıcı · ses ikonu + volume slider.

### 6.3 Çalma durumları
| Durum | Pencere başlığı | Satır işareti | Durum çubuğu solu | Seekbar | Devre dışı butonlar |
|---|---|---|---|---|---|
| Playing | `Northern Static – Harbour Lights — Lorem` | ▶ (accent) | `FLAC \| 1411 kbps \| 44100 Hz \| stereo \| 1:23 / 4:56` | etkin, ilerler | — |
| Paused | `Northern Static – Harbour Lights (paused) — Lorem` | ❚❚ (accent) | `… \| 1:23 / 4:56 (paused)` | etkin, donmuş | — |
| Stopped | `Lorem` | yok | `Stopped.` | devre dışı, başparmak 0'da, dolgu yok | Stop, Pause |

- Aktif playlist boşken ve durmuşken ayrıca Play, Previous, Next, Random devre dışı.
- Pause, playing ⇄ paused arasında geçiş yapar. Paused iken Play devam ettirir; aksi halde odaklı satırı (yoksa ilk seçili, yoksa ilk satırı) baştan çalar.
- Durum çubuğu sağı: `46 tracks | 3:37:23` (aktif playlist'in parça sayısı + toplam süre; 1 saatin altında `m:ss`).
- Hız 1.00× değilse durum çubuğu solunun sonuna ` | 1.25×` eklenir.
- Radyo: `MP3 | 128 kbps | 44100 Hz | stereo | 12:34` (geçen süre, toplam yok), seekbar devre dışı, başlıkta ICY başlığı varsa `Artist – Title — Lorem`, yoksa istasyon adı.
- Başlık metninde tire U+2013 (–), ayraç U+2014 (—).

### 6.4 Satır sağ tık menüsü
Tasarımdaki dört ana madde aynen ve bu sırayla üstte kalır: **Play** (Semibold, varsayılan öğe, `Enter`), **Add to queue**, **Remove** (`Del`), ardından ek grup: Show in Explorer · Send to ▸ (New playlist · <playlist adları>) · Rating ▸ (1–5 · Clear) · ReplayGain ▸ · Tagging ▸ · Lyrics ▸ · ayırıcı · **Properties** (`Alt+Enter`, en altta).
Kuyruğa eklenen satır, işaret sütununda kuyruk sırasını rakamla gösterir (1, 2, 3…).

---

## 7. Tasarım spesifikasyonu

Bütün değerler 96 DPI, sRGB hex. **Tema token'ları** renkleri, **düzenler** yapıyı ve ölçüleri belirler; her düzen her iki temayla çalışır (4 kombinasyon).

### 7.1 Tema token'ları

| Token | Light | Dark | Kullanım |
|---|---|---|---|
| `caption` | `#FFFFFF` | `#222327` | Başlık çubuğu (DWM) |
| `menubar.bg` | `#FFFFFF` | `#222327` | Menü çubuğu |
| `chrome.bg` | `#F0F0F0` | `#222327` | Toolbar, yan panel zemini (A), splitter, durum çubuğu, A'da pasif sekme, B'de sekme şeridi |
| `surface` | `#FFFFFF` | `#1A1B1E` | Playlist, ağaç, özellikler, kapak paneli, söz paneli, A'da aktif sekme |
| `header.bg` | `#FFFFFF` | `#26272B` | Sütun başlığı, B'de aktif sekme |
| `group.bg` | `#F7F7F7` | `#222327` | Özellikler grup satırı |
| `text` | `#000000` | `#C2C3C7` | Birincil metin |
| `text.secondary` | `#6D6D6D` | `#909299` | Özellik adları, boş durum ipucu, B'de # ve süre sütunu, ağaçta sayı/yıl |
| `text.header` | `#4C607A` | `#909299` | Sütun başlığı metni |
| `text.disabled` | `#A0A0A0` | `#55575D` | Devre dışı metin |
| `icon` | `#1F1F1F` | `#C2C3C7` | Toolbar ikonları, combo oku, ses ikonu |
| `icon.disabled` | `#A0A0A0` | `#55575D` | Devre dışı ikon, boyut tutamacı |
| `line` | `#D9D9D9` | `#33353A` | Panel çerçeveleri, sekme kenarı, toolbar alt / durum çubuğu üst kenarı, A grup çizgisi |
| `line.header` | `#E5E5E5` | `#33353A` | Sütun başlığı ayırıcıları ve alt kenarı |
| `line.soft` | `#EBEBEB` | `#26272B` | Özellik grup satırı alt kenarı, B grup başlığı üst kenarı |
| `line.toolbar` | `#C8C8C8` | `#3A3C41` | Toolbar grup ayırıcıları |
| `accent` | `COLOR_HIGHLIGHT` (`#0078D7`) | `#4DB6AC` | Seçim (light), çalan işareti, slider dolgu/başparmak, B aktif sekme çizgisi, odak |
| `accent.hover` | `#005FB8` | `#71C5BD` | Slider başparmak hover |
| `accent.pressed` | `#004C93` | `#3A8981` | Slider başparmak sürükleme |
| `selection` | `#0078D7` | `#264040` | Seçili satır (dark: accent %24 + surface) |
| `selection.text` | `#FFFFFF` | `#C2C3C7` | Seçili satır metni (dark'ta `text.secondary` sütunları da bu renge döner) |
| `selection.inactive` | `#D9D9D9` | `#2C2E33` | Liste odakta değilken seçim (metin `text`) |
| `focus` | 1 px noktalı `#000000` (seçili satırda `#FFFFFF`) | 1 px düz `accent` | Odak dikdörtgeni, satırın 1 px içine |
| `hover.row` | `#E5F3FF` | `#23252A` | Satır/ağaç düğümü hover |
| `hover.chrome` / kenar | `#E5F3FF` / `#CCE8FF` | `#2E3035` / `#3A3C41` | Toolbar butonu, menü çubuğu öğesi hover |
| `pressed` / kenar | `#CCE8FF` / `#99D1FF` | `#383A40` / `#45474D` | Basılı buton / açık menü çubuğu öğesi |
| `header.hover` | `#D9EBF9` | `#2E3035` | Sütun başlığı hover (dark'ta metin `text`) |
| `control.bg` / kenar | `#E1E1E1` / `#ADADAD` | `#2B2D31` / `#3A3C41` | Combo, push button, arama kutusu (dark arama kutusu zemini `#222327`) |
| `control.hover` / kenar | `#E5F1FB` / `#0078D7` | `#2B2D31` / `#55575D` | Combo/buton hover |
| `slider.track` | `#B4B4B4` | `#3A3C42` | Seek/volume izi |
| `slider.disabled` | `#C2C2C2` | `#45474D` | Durmuşken seek başparmağı |
| `nowplaying` | zemin `#FFFFE1`, metin `#000000` Semibold | zemin değişmez, metin `accent` Semibold | Çalan satır |
| `menu.bg` / kenar | `#F2F2F2` / `#CCCCCC` | `#26272B` / `#3A3C41` | Açılır menüler |
| `menu.hover` | `#91C9F7` | `#264040` | Menü sıcak öğe |
| `menu.accel` | `#5F5F5F` (hover'da `#000000`) | `#909299` (hover'da `#C2C3C7`) | Kısayol metni |
| `menu.separator` | `#CCCCCC` | `#3A3C41` | Menü ayırıcı |
| `tab.hover` | `#E5F3FF` | `#2A2C31` | Sekme hover (dark'ta metin `text`) |
| `scroll.track` | `#F0F0F0` | `#1A1B1E` | Scrollbar izi |
| `scroll.thumb` | `#CDCDCD` · hover `#A6A6A6` · sürükle `#606060` | `#3A3C42` · hover `#4A4C53` · sürükle `#55575D` | Scrollbar başparmağı |

Splitter sürüklenirken önizleme çizgisi çizilmez; düzen anında güncellenir. Dark temada tek vurgu rengi vardır (`#4DB6AC`); başka renk kullanma. Kontrast: bütün metinler zeminlerine karşı en az 4.5:1 (değerler buna göre seçildi; değiştirme).

### 7.2 Tipografi
| Rol | Font | Boyut | Ağırlık | Renk |
|---|---|---|---|---|
| Temel arayüz (satırlar, menüler, sekmeler, özellikler, durum çubuğu) | Segoe UI | 9 pt · 12 px, satır kutusu 16 px | 400 | `text` |
| Grup başlığı | Segoe UI | 12 px | 600 | `text` |
| Çalan satır | Segoe UI | 12 px | 600 | §7.1 `nowplaying` |
| Sütun başlığı | Segoe UI | 12 px | 400 | `text.header` |
| Özellik adı | Segoe UI | 12 px | 400 | `text.secondary` |
| Sayılar (#, süre, durum çubuğu, ağaç sayıları) | Segoe UI, `tnum` | 12 px | 400 | ilgili renk |
| Menüde varsayılan öğe | Segoe UI | 12 px | 600 | `text` |
| Söz satırı | Segoe UI | 13 px (Small 12 / Medium 13 / Large 15), satır yüksekliği 22 px | 400; aktif satır 600 | §13.4 |
| Pencere başlığı | sistem | — | — | DWM çizer |

Her ağırlık için ayrı `IDWriteTextFormat`. Metin satır içinde dikey ortalanır.

### 7.3 Ortak bileşen ölçüleri
| Bileşen | Değer |
|---|---|
| Başlık çubuğu | 31 px, sistem çizer; başlık butonları 46×31 |
| Menü çubuğu | 20 px; öğe dolgusu 0 7; hover/basılıda 1 px kenar; sol boşluk 2 |
| Toolbar | 30 px (29 + 1 px alt kenar `line`), dolgu 0 6 0 4, zemin `chrome.bg` |
| Toolbar butonu | 24×22, aralık 1 px, ikon 16×16 ortada, 1 px kenar (normalde şeffaf) |
| Toolbar ayırıcısı | 1×20 `line.toolbar`; butonlardan sonra sol 5 / sağ 6, diğerlerinde iki yanda 8 |
| Order combo | 128×22, metin içeriden 6, ok 16×16 sağdan 3 / üstten 3, kenar 1 px |
| Seekbar | kalan genişlik, min 160; tıklama alanı 22 yüksek; iz 4 px (y=9); başparmak 8×18 (y=2); dolgu başparmak merkezinde biter |
| Volume | ikon 16 + 4 boşluk, slider 96×22 (seekbar ile aynı parçalar); dB eğrisi, tooltip `Volume: -2.9 dB` |
| Durum çubuğu | 22 px (21 + 1 px üst kenar `line`), dolgu 0 2 0 6, sağda 12×12 boyut tutamacı, sol/sağ arası min 16 |
| Splitter | 4 px, renk `chrome.bg`, çizgi yok; imleç `IDC_SIZEWE`/`IDC_SIZENS`; iki yanda 2 px tolerans |
| Sütun başlığı | 20 px; hücre dolgusu 0 6; sağda 1 px ayırıcı `line.header`; sıralı sütunda başlığın sağında 7×4 ok (`text.header`) |
| Hücre | dolgu 0 6, üç nokta kırpma; # ve Duration sağa hizalı |
| Satır işareti | 16×16 ikon, 20 px sütunda ortalı |
| Açılır menü | genişlik içeriğe göre, min 200; dolgu 2; öğe 22 px; metin x=28 (ikon/onay boşluğu); kısayol sağa hizalı, içeriden 12; ayırıcı 1 px, kenar boşluğu 3·2·3·28; alt menü oku 16 px, sağdan 4 |
| Menü yerleşimi | sol üst köşe imleçte; pencere/ekran kenarını aşarsa sola/yukarı döner |
| Push button | 23 yüksek, min 75 genişlik, dolgu 0 12, kenar 1 px; varsayılan buton kenarı `accent` |
| Checkbox | 13×13 kutu, 1 px kenar (light `#333333`, dark `#909299`), etiket 6 px sağda, satır 22; işaretli: zemin `accent`, onay işareti 1.5 px çizgi (light `#FFFFFF`, dark `#1A1B1E`); hover kenar `accent` |
| Text edit (native) | 22 yüksek, 1 px kenar `control` kenarı, odakta `accent` |
| Tooltip | `menu.bg` zemin, `menu` kenar, dolgu 4 6, 500 ms gecikme |

### 7.4 Düzen A — Classic

**Bölme hiyerarşisi (varsayılan 1280×800):**
```
Window 1280×800 (min 800×500)
├─ Title bar 31 (DWM)
├─ Menu bar 20
├─ Toolbar 30
├─ Body (kalan; varsayılan 697, min 397)
│  ├─ Side panel  w 260 (200–400), dolgu üst 4 · sol 4 · alt 4 · sağ 0, zemin chrome.bg
│  │  ├─ Album art  h 256 (96–480; ayrıca ≤ body − 128), 1 px line çerçeve, zemin surface;
│  │  │             görüntü kare, çerçevenin içine sığdırılır (varsayılan 254×254)
│  │  ├─ H-splitter 4
│  │  └─ Properties  kalan (min 120)
│  ├─ V-splitter 4 (x = 260…264)
│  └─ Playlist area  kalan (min w 400), dolgu üst 4 · sağ 4 · alt 4 · sol 0
│     ├─ Tabs 24
│     └─ Playlist (1 px line çerçeve, üst kenar yok): column header 20 + satırlar
└─ Status bar 22
```
Pencere küçülürken önce side panel 200'e, sonra album art küçülür. Splitter konumları config'e yazılır.

**Properties paneli:** zemin `surface`, 1 px `line` çerçeve; başlık 20 px ("Name" 88 px | "Value"); satır 19 px; ad sütunu 88 px; grup satırı 19 px, Semibold, zemin `group.bg`, alt kenar `line.soft`. Gruplar ve alanlar: **Metadata** (Artist, Title, Album, Date, Genre, Track number, Total tracks) · **Location** (File name, Folder, File size) · **General** (Duration, Sample rate, Channels, Bits per sample, Bitrate, Codec, Encoding). Çoklu seçimde farklı değerler `«multiple values»`; Duration ve File size toplanır (`33:50 (8 tracks)`). Seçim yoksa: `No items selected` (`text.secondary`, dolgu 8 6). Kapalı formatta bits per sample `—`.

**Album art paneli:** çalarken çalan parçanın, durmuşken odaklı/seçili parçanın kapağı. Yoksa ortada `No album art` (`text.secondary`). Sağ tık: Save cover as… · Copy · Embed into selected files.

**Sekmeler (A):** şerit 24 px, alt kenar 1 px `line`, sol boşluk 2. Pasif sekme: 21 yüksek, dolgu 0 10, 1 px `line` kenar (alt yok), zemin `chrome.bg`, komşuyla −1 px bindirme. Aktif sekme: 24 yüksek, zemin `surface`, alt kenarı 1 px aşağı taşar (şerit çizgisini örter). Hover: `tab.hover`.

**Playlist (A):** sütunlar: işaret 20 · # 36 (sağa) · Title kalan (min 120) · Artist 200 · Album 240 · Duration 64 (sağa). Scrollbar 17 px (SM_CXVSCROLL), her zaman yer ayrılır; başlık sağdan 17 px dolgulu. Satır 19 px.
**Grup başlığı (A):** 22 px (3 üst + 19), metin x=6, Semibold `text`, metinden 8 px sonra sağ kenara kadar 1 px `line` çizgisi. Format: `%album artist% – %album% (%date%)`.

**Lyrics (A):** A düzeninde söz paneli yoktur; `View › Lyrics` ayrı bir araç penceresi açar (360×520, min 260×200, sahip pencereye bağlı, konumu kaydedilir). İçerik §13.4 ile aynı.

### 7.5 Düzen B — Advanced (görselleştirme şeridi YOK)

```
Window 1280×800
├─ Title bar 31 · Menu bar 20 · Toolbar 30
├─ Body (kalan; varsayılan 697)
│  ├─ Library pane  w 240 (180–400), zemin surface
│  │  ├─ Arama kutusu alanı: dolgu 6 6 4 6, kutu 22 yüksek (büyüteç 16 + 4 boşluk + native EDIT)
│  │  └─ Tree (kalan)
│  ├─ V-splitter 4
│  ├─ Playlist pane  kalan (min 400), zemin surface
│  │  ├─ Tabs 24 (şerit zemini chrome.bg)
│  │  └─ Column header 20 + satırlar
│  ├─ V-splitter 4
│  └─ Right pane  w 300 (220–480), zemin surface
│     ├─ Album art alanı h 300 (120–480), dolgu 6, görüntü = min(w, h) − 12 (varsayılan 288×288)
│     ├─ H-splitter 4
│     ├─ Lyrics başlığı 22 ("Lyrics" Semibold solda, kaynak etiketi sağda; ikisi de text.secondary; dolgu 0 10; alt kenar line)
│     └─ Lyrics gövdesi (kalan), dolgu 8 10
└─ Status bar 22
```
Splitter sınırları birbirini korur: `libW ≤ min(400, W − 8 − rightW − 400)`, `rightW ≤ min(480, W − 8 − libW − 400)`.

**Ağaç (B):** satır 20 px; girinti 4 + seviye × 14; ok alanı 16×20 (`text.secondary`, sağ ok ▸ / aşağı ok ▾ çizgi ikonları §7.8); etiket; sağda sayı/yıl (`text.secondary`, sola 8 px boşluk), sağ dolgu 8. Kök: `All Music` + `16 albums`; sanatçı düğümü + albüm sayısı; albüm düğümü + yıl. Ayrıca kök seviyesinde **Radio** düğümü (§14.3). Seçili + odaklı: `selection` + 1 px `focus`; ağaç odakta değilse `selection.inactive`. Arama: yazdıkça filtreler (sanatçı adı eşleşirse tüm albümleri, değilse eşleşen albümleri gösterir, eşleşenler açık gelir); sonuç yoksa `No matches` (dolgu 6 10 6 34). Tıklama seçer; oka tıklama ya da çift tıklama açar/kapatır; `Enter` veya çift tıklama (yaprakta) seçimi "Library Selection" playlist'ine gönderir ve o sekmeyi aktif yapar. Sağ tık: Send to current playlist · Add to current playlist · Send to new playlist · Play. Ağaç görünümü seçimi (arama kutusunun sağ tık menüsü ve Preferences): Artist › Album (varsayılan; artist = album artist, yoksa artist) · Genre › Artist › Album · Year › Album · Folder.

**Sekmeler (B):** şerit 24 px, zemin `chrome.bg`. Sekme: 24 yüksek, dolgu 0 12, üstte 2 px kenar (pasifte şeffaf), sağda 1 px `line`, metin `text.secondary`. Hover: zemin `tab.hover`, metin `text`. Aktif: zemin `header.bg`, metin `text`, üst kenar `accent`.

**Playlist (B):** sütunlar: işaret 20 · # 32 (sağa, `text.secondary`) · Title kalan (min 120) · Artist 150 · Album 170 · Duration 56 (sağa, `text.secondary`). Satır 20 px. Scrollbar 12 px ince: iz `scroll.track`, başparmak 6 px (her yanda 3 px boşluk), köşesiz; başlık sağdan 12 px dolgulu.
**Grup başlığı (B):** 40 px, dolgu 0 8, aralık 8, üst kenar 1 px `line.soft`; solda 32×32 kapak; sağında iki satır: 1) `%album artist% – %album% (%date%)` Semibold `text`; 2) `%genre% · %codec% · N tracks · m:ss` `text.secondary`. Kapak küçük resimleri LRU önbellekte en fazla 64 adet tutulur.

### 7.6 Durumlar

**Playlist satırı** (öncelik: seçili › çalan › hover › normal; çizim sırası: zemin → odak → metin):
| Durum | Light | Dark |
|---|---|---|
| Normal | zemin `#FFFFFF`, metin `#000000` | zemin `#1A1B1E`, metin `#C2C3C7` (# ve süre `#909299`) |
| Hover (seçili/çalan değilse) | `#E5F3FF` | `#23252A` |
| Seçili (liste odakta) | `#0078D7`, metin `#FFFFFF` | `#264040`, bütün metin `#C2C3C7` |
| Seçili + odaklı | + 1 px noktalı `#FFFFFF` odak çerçevesi | + 1 px düz `#4DB6AC` |
| Odaklı, seçili değil | 1 px noktalı `#000000` | 1 px düz `#4DB6AC` |
| Çalan | zemin `#FFFFE1`, metin `#000000` Semibold, ▶/❚❚ `#0078D7` | metin + işaret `#4DB6AC` Semibold |
| Çalan + seçili | zemin `#0078D7`, metin + işaret `#FFFFFF` Semibold | zemin `#264040`, metin + işaret `#4DB6AC` Semibold |
| Seçili, liste odakta değil | `#D9D9D9`, metin `#000000`, odak gizli | `#2C2E33`, odak gizli |

Liste "odakta" = son tıklanan bölme. Diğer bölmeye (ağaç, özellikler, sağ panel) tıklanınca playlist seçimi pasif renge döner.

**Toolbar butonu:**
| Durum | Light (zemin / kenar / ikon) | Dark |
|---|---|---|
| Normal | şeffaf / şeffaf / `#1F1F1F` | şeffaf / şeffaf / `#C2C3C7` |
| Hover | `#E5F3FF` / `#CCE8FF` / `#1F1F1F` | `#2E3035` / `#3A3C41` / `#C2C3C7` |
| Basılı | `#CCE8FF` / `#99D1FF` / `#1F1F1F` | `#383A40` / `#45474D` / `#C2C3C7` |
| Devre dışı | şeffaf / şeffaf / `#A0A0A0`, hover yok | şeffaf / şeffaf / `#55575D` |
| Klavye odağı | + 1 px noktalı `#000000`, 2 px içeride | + 1 px düz `accent` |

**Slider başparmağı (seek, volume):** normal `accent` · hover `accent.hover` · sürükleme `accent.pressed` · devre dışı `slider.disabled`, 0 konumunda, dolgu yok.

**Menü çubuğu öğesi:** hover `hover.chrome` + kenar; açıkken `pressed` + kenar. `Alt` basılınca mnemonic alt çizgileri görünür; `Alt`/`F10` menü çubuğunu klavye moduna alır; ok tuşları, `Enter`, `Esc` çalışır.

**Combo:** normal `control`, hover `control.hover`, odak kenarı `accent`; açılınca §7.3 açılır menüsünü kullanır, seçili öğenin solunda onay işareti.

**Boş playlist:** sütun başlığı görünür; liste alanında ortalanmış iki satır, 60 px alt dolguyla yukarı kaydırılmış: `This playlist is empty` (12 px Semibold `text`) ve 4 px altında `Drag files here, or use File › Add files… (Ctrl+O)` (12 px `text.secondary`). Scrollbar izi çizilir, başparmak yok.

**Sağ tık menüsü:** §6.4 öğeleri, §7.3 ölçüleri, §7.1 menü renkleri. Play Semibold.

**Ağaç düğümü:** normal / hover `hover.row` / seçili `selection` / seçili+odaklı + `focus` / pasif `selection.inactive`.

**Söz satırı:** §13.4.

### 7.7 Ek pencereler (aynı token'lar ve bileşenler; DWM başlık çubuğu; temaya göre koyu başlık)
| Pencere | Boyut | İçerik |
|---|---|---|
| Preferences | 720×520 (min 640×480) | Solda 180 px sayfa listesi (satır 20); sağda sayfa içeriği, dolgu 12, satır aralığı 6, grup başlığı Semibold; altta sağda OK · Cancel · Apply (75×23, aralık 6, kenar boşluğu 12). Sayfalar §17.2 |
| Properties | 560×520 (min 480×400) | Sekmeler: Metadata · Details. Metadata: Name/Value tablosu (çift tık veya F2 ile düzenle, `«multiple values»` korunur), "Add field" / "Remove field". Altta solda Tools ▸ (Auto track number · Format from file name… · Capitalize), sağda OK · Cancel · Apply |
| Format from file name | 520×360 | Desen alanı (örn. `%tracknumber% - %title%`), önizleme listesi (File name → alanlar), OK · Cancel |
| Library search | 760×500 (min 560×360) | Üstte sorgu kutusu (anlık), altında playlist görünümünde sonuçlar; altta Send to playlist · Add to playlist · New playlist |
| Lyrics search | 640×440 | Artist, Title, Album, Duration alanları + Search; sonuç listesi (Source, Artist, Title, Album, Duration, Synced ✓); sağda önizleme; Use · Cancel |
| Lyrics editor | 520×480 | Native çok satırlı EDIT, monospace değil Segoe UI 12; Save · Cancel |
| Radio browser | 900×560 (min 700×400) | §14.2 |
| Equalizer | 520×250, sabit | Enabled checkbox, preset combo, Preamp + 10 dikey slider (31, 62, 125, 250, 500, 1k, 2k, 4k, 8k, 16k Hz), ±12 dB, slider 24×140, değer etiketi altta; Save preset… · Reset |
| Lyrics (A) | 360×520 (min 260×200) | §13.4 paneli |
| About | 380×220, sabit | Logo (32 px), `Lorem`, sürüm, `GPL-3.0-or-later`, "Third-party licenses…" butonu (THIRD_PARTY_LICENSES metnini gösterir), OK |

### 7.8 İkonlar (16×16 ızgara, tek renk, koda gömülü D2D geometrileri)
Sadece dikdörtgenlerden oluşan ikonları `D2D1_ANTIALIAS_MODE_ALIASED` ile çiz (keskin kalsın), eğik kenarlı olanları antialias ile. Koordinatlar DIP'tir; 96 DPI'da piksel ızgarasına oturur.

| İkon | Geometri |
|---|---|
| Stop | dikdörtgen (3,3) 10×10 dolu |
| Play | yol `M4 2.5 V13.5 L13 8 Z` dolu |
| Pause | dikdörtgenler (3.5,3) 3×10 ve (9.5,3) 3×10 |
| Previous | dikdörtgen (3,3) 2×10 + yol `M13 3 V13 L6 8 Z` |
| Next | yol `M3 3 V13 L10 8 Z` + dikdörtgen (11,3) 2×10 |
| Random | 1 px çizgi dikdörtgen (2.5,2.5) 11×11 + r=1.2 daireler (5.5,5.5), (8,8), (10.5,10.5) |
| Volume | yol `M2 6 H5 L9 3 V13 L5 10 H2 Z` dolu + 1.2 px yay `M11 5.5 c0.9 0.7 1.4 1.6 1.4 2.5 s-0.5 1.8 -1.4 2.5` |
| Combo oku / ağaç açık | 1.2 px çizgi `(4.5,6.5)–(8,10)–(11.5,6.5)` |
| Ağaç kapalı | 1.2 px çizgi `(6.5,4.5)–(10,8)–(6.5,11.5)` |
| Arama | 1.2 px daire merkez (7,7) r=4.5 + çizgi (10.3,10.3)–(14,14) |
| Çalan işareti | yol `M5 4 V12 L12 8 Z` |
| Duraklatıldı işareti | dikdörtgenler (5,4) 2×8 ve (9,4) 2×8 |
| Sıralama oku | 7×4 üçgen (artan ▲ / azalan ▼), `text.header` |
| Boyut tutamacı (12×12) | 2×2 kareler: (9,9) (9,5) (5,9) (9,1) (5,5) (1,9), `icon.disabled` |
| Uygulama logosu | dolu kare (1,1) 14×14 (light `#1F1F1F`, dark `#C2C3C7`) + "L" yolu `M5 4 H6.6 V10.4 H11 V12 H5 Z` zıt renkte |

`xtask icon` komutu logoyu 16, 20, 24, 32, 48, 64, 256 px PNG olarak WIC ile render edip `res/lorem.ico`'ya paketler. Görev çubuğu küçük resim butonları ve tepsi ikonu aynı geometrilerden HICON olarak üretilir.

---

## 8. Ses motoru

### 8.1 Zincir
`Decoder (f32 interleaved) → CUE bölge kırpma → ReplayGain (+preamp, clipping önleme) → Ekolayzer → Hız (WSOLA) → Resampler (rubato) → Crossfade/Fade karıştırıcı → Volume (dB, 10 ms rampa) → Dither + format dönüşümü → WASAPI`

- **Decoder arayüzü:** `open(source) -> Box<dyn Decoder>`; `spec()` (rate, channels, bits, codec, bitrate, lossless), `duration()`, `seek(time)`, `read(&mut [f32]) -> frames`. Hata olursa bir sonraki parçaya geç, durum çubuğunda `Cannot play: <dosya> (<neden>)` 5 sn göster.
- **WASAPI shared:** event-driven, varsayılan 100 ms tampon (50–500 ayarlanabilir), mix formatı float; kaynak hızı farklıysa rubato ile dönüştür.
- **WASAPI exclusive:** dosyanın kendi formatını `IsFormatSupported` ile dene (32/24/16 bit int, sonra float), olmazsa en yakın hız/bit. **Bit-perfect yol:** volume 0 dB, ReplayGain kapalı, EQ kapalı, hız 1.00×, crossfade yok ise bütün DSP atlanır ve örnekler dokunulmadan gönderilir. Bit-perfect durumu Preferences › Output'ta "Bit-perfect: yes/no (neden)" olarak gösterilir. Exclusive başarısız olursa shared'e düş, durum çubuğunda bildir.
- **Cihaz seçimi:** `Playback › Output device` menüsü `IMMDeviceEnumerator` ile doldurulur; "Follow default" varsayılan. `IMMNotificationClient`: varsayılan cihaz değişirse (Follow default açıkken) yeni cihazda aynı konumdan devam et; seçili cihaz çıkarılırsa varsayılana geç, o da yoksa duraklat.
- **Gapless:** parçanın sonuna 5 sn kala sıradaki parça prefetch thread'inde açılır; örnek düzeyinde kesintisiz birleştirme. MP3 için LAME/iTunSMPB encoder delay/padding bilgisi uygulanır (Symphonia'nın gapless seçeneği açık).
- **Crossfade:** 0–10 sn (0 = kapalı = gapless). Sadece otomatik geçişte; aynı albümün ardışık parçalarında uygulanmaz (ayarla değiştirilebilir). Elle atlamada 100 ms kısa fade.
- **Duraklat/durdur fade:** varsayılan 150 ms (0–500 ms).
- **ReplayGain okuma:** mod: Off · Track · Album · Smart (aynı albüm art arda çalıyorsa album, değilse track); preamp −15…+15 dB (etiketli), etiketsiz için ayrı preamp; clipping önleme (peak'e göre). Referans −18 LUFS.
- **ReplayGain tarayıcı:** `ebur128` ile integrated loudness + true peak; "as tracks" / "as albums"; sonuçlar `REPLAYGAIN_TRACK_GAIN/PEAK`, `REPLAYGAIN_ALBUM_GAIN/PEAK` olarak yazılır (biçim `-6.53 dB`, `0.988123`). Paralel tarama (çekirdek − 1), ilerleme durum çubuğunda: `ReplayGain: 12 / 46`.
- **Ekolayzer:** 10 bant peaking biquad (Q 1.41) + preamp, ±12 dB; preset'ler: Flat, Bass boost, Treble boost, Vocal, kullanıcı preset'leri (`%APPDATA%\Lorem\eq\*.toml`).
- **Hız:** 0.50–2.00×, adım 0.05, perde korumalı WSOLA (kendi uygulaman). 1.00× iken tamamen devre dışı.
- **Volume:** −60…0 dB, slider konumu dB eğrisinde; 0 = mute.
- **Kuyruk:** "Add to queue" sırası Next/otomatik geçişte önce gelir; kuyruk boşalınca playlist sırasına döner.
- **Stop after current:** bir kez uygulanır, sonra kendini kapatır.
- **Kaldığı yerden devam:** çıkışta ve her 30 sn'de `state.toml`'a playlist, parça yolu, konum, durum yazılır; açılışta aynı parça aynı konumda **duraklatılmış** olarak yüklenir.
- **Cursor follows playback:** açıksa çalan parça değişince odak ona geçer ve görünür alana kaydırılır.
- **Order:** Default (sonda durur), Repeat playlist, Repeat track (otomatik geçişte aynı parça; Next yine sonrakine geçer), Shuffle (aynı parçayı art arda seçmez; geçmiş tutulur, Previous geçmişte geri gider).
- **Thread:** audio thread `AvSetMmThreadCharacteristicsW("Pro Audio")`; ses thread'inde bellek ayırma yok (tamponlar önceden ayrılır).

## 9. Formatlar ve decoder matrisi
| Format | Decoder | Not |
|---|---|---|
| FLAC | Symphonia | Gömülü CUESHEET desteklenir |
| MP3 | Symphonia | Gapless bilgisi |
| AAC / M4A | Symphonia (AAC-LC) → Media Foundation (HE-AAC vb.) | |
| ALAC | Symphonia | |
| Ogg Vorbis | Symphonia | |
| Opus | Symphonia Ogg demuxer + libopus (vendored) | 48 kHz çıkış, pre-skip ve output gain uygulanır |
| WAV, AIFF | Symphonia | |
| WavPack | libwavpack (vendored) | Hybrid modda .wvc varsa kullanılır |
| APE | Monkey's Audio SDK (lisans koşulu §4) | |
| DSD (DSF, DFF) | Kendi ayrıştırıcın + DSD→PCM | DSD64/128/256 → FIR alçak geçiren + desimasyon ile 88.2 kHz (DSD256 için 176.4 kHz) 24 bit, −6 dB kazanç; DSF içindeki ID3v2 okunur |
| CUE sheet | Kendi ayrıştırıcın | Harici `.cue` + tek görüntü dosyası (FLAC/WAV/APE/WV); her track sanal öğe `path#N`; INDEX 01 başlangıç, sonraki INDEX 01 bitiş; görüntü dosyası ayrıca listelenmez |
| İnternet radyosu | WinHTTP akış → Symphonia | §14 |
| Diğer her şey | Önce Symphonia probe, başarısızsa Media Foundation `IMFSourceReader` (PCM float) | |

`xtask gen-fixtures`: test dosyalarını üretir — WAV/AIFF (Rust), FLAC/ALAC/AAC/MP3 (Media Foundation Sink Writer encoder'ları), Opus (libopus encoder), WavPack (libwavpack encoder), APE (SDK compressor varsa), DSF (kendi 1-bit sigma-delta üreticin), CUE (WAV + .cue). Vorbis gibi üretilemeyenler için Wikimedia Commons'tan kamu malı/CC0 kısa bir dosya indirilebilir; kaynağını ve lisansını `tests/fixtures/README.md`'ye yaz.

---

## 10. Medya kütüphanesi

### 10.1 Veritabanı
`%APPDATA%\Lorem\library.db` (taşınabilir modda exe yanında `data\`). SQLite WAL modu, `cache_size = -2048` (2 MB), `temp_store = FILE`, `mmap_size = 0`.

```sql
CREATE TABLE tracks(
  id INTEGER PRIMARY KEY, path TEXT NOT NULL COLLATE NOCASE, subsong INTEGER NOT NULL DEFAULT 0,
  size INTEGER, mtime INTEGER, added INTEGER, duration_ms INTEGER,
  codec TEXT, bitrate INTEGER, samplerate INTEGER, channels INTEGER, bits INTEGER, lossless INTEGER,
  title TEXT, artist TEXT, album_artist TEXT, album TEXT, date TEXT, year INTEGER, genre TEXT,
  track_no INTEGER, track_total INTEGER, disc_no INTEGER, disc_total INTEGER, comment TEXT,
  rg_track_gain REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL,
  has_art INTEGER, has_lyrics INTEGER, in_library INTEGER NOT NULL DEFAULT 0, missing INTEGER NOT NULL DEFAULT 0,
  UNIQUE(path, subsong));
CREATE TABLE track_values(track_id INTEGER, field TEXT, value TEXT);   -- çoklu değerler (artist, genre, album_artist…)
CREATE TABLE stats(key TEXT PRIMARY KEY, play_count INTEGER, first_played INTEGER, last_played INTEGER, rating INTEGER); -- key = path#subsong, yeniden taramada kaybolmaz
CREATE TABLE folders(id INTEGER PRIMARY KEY, path TEXT UNIQUE, watch INTEGER);
CREATE TABLE lyrics_cache(key TEXT PRIMARY KEY, source TEXT, synced TEXT, plain TEXT, instrumental INTEGER, not_found INTEGER, fetched_at INTEGER);
CREATE TABLE lyrics_offsets(key TEXT PRIMARY KEY, offset_ms INTEGER);
CREATE TABLE radio_favorites(uuid TEXT PRIMARY KEY, name TEXT, url TEXT, codec TEXT, bitrate INTEGER, countrycode TEXT, tags TEXT, added INTEGER);
CREATE TABLE radio_recent(uuid TEXT PRIMARY KEY, name TEXT, url TEXT, played_at INTEGER);
CREATE TABLE scrobble_queue(id INTEGER PRIMARY KEY, service TEXT, payload TEXT, created INTEGER, attempts INTEGER);
CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album_artist, album, genre, content='tracks', content_rowid='id');
```
İndeksler: `album_artist, album, disc_no, track_no`; `genre`; `year`; `path`. Şema sürümü `PRAGMA user_version` ile; açılışta göç (migration) uygulanır. FTS5 `bundled` derlemede yoksa `LIBSQLITE3_FLAGS` ile etkinleştir; olmuyorsa indeksli `LIKE` ile devam et ve `DECISIONS.md`'ye yaz.

### 10.2 Tarama ve izleme
- Preferences › Library'de klasör ekle/kaldır, "Watch for changes" kutusu (varsayılan açık).
- Tarama: iteratif dizin gezintisi; desteklenen uzantılar; `(size, mtime)` değişmemişse etiket okuma atlanır; 500'lük toplu transaction; ilerleme durum çubuğunda `Scanning library… 12,345 / 150,000` (sağ tarafın solunda, `text.secondary`).
- Silinen dosyalar `missing = 1` olur, 30 gün sonra temizlenir (stats korunur).
- İzleme: her kök klasör için `ReadDirectoryChangesW` (alt klasörler dahil), değişiklikler 2 sn birleştirilip artımlı taranır; yeniden adlandırma eski kaydı günceller.
- Hedef: 150.000 dosyalık ilk tarama SSD'de ≤ 10 dk; değişiklik yokken yeniden tarama ≤ 30 sn; tarama sırasında arayüz donmaz.

### 10.3 Sorgu dili (Library search, otomatik playlist)
Dilbilgisi (büyük/küçük harf duyarsız, Türkçe İ/ı için Unicode case folding):
```
expr   := term (("AND" | "OR") term)*
term   := "NOT" term | "(" expr ")" | field op value | field ("MISSING" | "PRESENT") | words
op     := "HAS" | "IS" | "GREATER" | "LESS"
field  := artist | "album artist" | album | title | genre | date | year | tracknumber | codec | bitrate
          | samplerate | rating | playcount | "last played" | added | path | filename | comment
value  := "tırnaklı metin" | kelime | sayı
words  := düz kelimeler → title/artist/album_artist/album/genre içinde HAS (FTS5)
```
Ayrıca `"last played" DURING LAST 7 DAYS`, `added DURING LAST 30 DAYS`. Sorgu SQL'e **parametreli** derlenir (SQL injection yok). Hatalı sorguda kutunun altında `text.secondary` renkte hata mesajı, sonuçlar boşaltılmaz. Hedef: 150.000 parçada her tuş vuruşunda ≤ 50 ms.

### 10.4 Otomatik playlist
Playlist sekmesi sağ tık › "New autoplaylist…" → sorgu + sıralama alanı. İçerik kütüphane değiştikçe güncellenir, elle düzenlenemez; sekme adının sonuna ` (auto)` eklenir. "Library Selection" playlist'i B ağacından beslenir.

### 10.5 İstatistik ve puan
Bir parça %50'si veya 240 sn'si (hangisi önce) çalınınca `play_count++`, `last_played` güncellenir. Puan 1–5 sadece veritabanında tutulur. Ek sütunlar: Rating (`★★★☆☆`, U+2605/U+2606, DirectWrite font fallback), Play count, Last played.

## 11. Etiketler
- Okuma/yazma `lofty` ile (ID3v1/v2.3/v2.4, Vorbis comment, MP4, APE, FLAC, WavPack). Lofty'nin desteklemediği formatta salt okunur kendi ayrıştırıcın; yazma pasif (Properties'te alanlar gri).
- Çoklu değer: ayrı çerçeveler veya `; ` ayırıcı → `track_values`.
- Properties penceresi (§7.7): tekli/çoklu seçim, alan ekle/sil, toplu düzenleme (değiştirilen alan bütün seçime yazılır, `«multiple values»` dokunulmamış alanları korur).
- Auto track number: seçimi playlist sırasına göre 1..N numaralar, `Total tracks` = N.
- Format from file name: desen alanları `%artist% %title% %album% %tracknumber% %date% %genre% %album artist% %discnumber%` + `%_%` (yoksay); önizleme listesi.
- Capitalize: Title Case (İngilizce kurallar, küçük kalacak kelimeler: a, an, the, of, in, on, and, or, to).
- Yazma tag writer thread'inde. Dosya şu an çalıyorsa yazma ertelenir (`Tag update queued (file in use)`), parça değişince uygulanır. Yazdıktan sonra kütüphane kaydı ve açık playlist'ler güncellenir.

## 12. Albüm kapağı
1. Gömülü ön kapak (yoksa ilk resim).
2. Klasör dosyaları (sırayla): `cover`, `folder`, `front`, `album`, `<album adı>` + `.jpg/.jpeg/.png/.webp` (webp WIC codec'i varsa).
3. Çevrimiçi (Preferences'ta açık/kapalı, varsayılan açık; sadece çalan albüm için, yerelde yoksa): MusicBrainz `https://musicbrainz.org/ws/2/release/?query=release:"<album>" AND artist:"<artist>"&fmt=json&limit=5` → en iyi eşleşmenin MBID'si → `https://coverartarchive.org/release/<mbid>/front-500`. MusicBrainz için IP başına saniyede en fazla 1 istek ve iletişim bilgisi içeren User-Agent zorunlu: `Lorem/<sürüm> ( https://github.com/shadesofdeath/lorem )`. 503 alınırsa üstel geri çekilme.
- Disk önbelleği: `%LOCALAPPDATA%\Lorem\art\<fnv64(album_artist|album)>_<px>.png`, WIC yüksek kaliteli küçültme; LRU, toplam 200 MB sınır.
- Bellekte sadece görünen bitmap'ler: A paneli 1 adet, B sağ panel 1 adet, B grup başlıkları için 32 px LRU 64 adet.
- Dışa aktar: Save cover as… (orijinal boyut), Copy (CF_DIB), Embed into selected files (tag writer).

## 13. Şarkı sözleri

### 13.1 Kaynak sırası
1. **Gömülü etiket:** SYLT (senkron) > USLT / Vorbis `LYRICS`, `UNSYNCEDLYRICS` / MP4 `©lyr`. İçerik LRC biçimindeyse senkron kabul edilir.
2. **Yerel dosya:** ses dosyasıyla aynı adlı `.lrc`, sonra aynı adlı `.txt` (düz); sonra Preferences'taki global söz klasörü (`<Artist> - <Title>.lrc`).
3. **Yerel önbellek** (`lyrics_cache`).
4. **LRCLIB** (Preferences'ta açık/kapalı, varsayılan açık).

İlk bulunan senkron sonuç kullanılır; sadece düz metin varsa, sonraki kaynaklarda senkron aranır, bulunamazsa düz metin gösterilir. Kaynak etiketi B panel başlığının sağında (`embedded`, `.lrc`, `cache`, `LRCLIB`; senkronsa önüne `synced · `).

### 13.2 LRCLIB API
- Taban: `https://lrclib.net`. User-Agent: `Lorem/<sürüm> (https://github.com/shadesofdeath/lorem)` (User-Agent'sız istemcilerin hız sınırı düşüktür).
- `GET /api/get?artist_name=&track_name=&album_name=&duration=` — süre saniye (1–3600); kayıtla en fazla ±2 sn fark varsa döner; yoksa 404 `TrackNotFound`.
- 404 olursa `GET /api/search?track_name=&artist_name=` (en fazla 20 kayıt) → süresi ±2 sn içinde ve normalize başlığı eşleşen ilk kayıt.
- Kayıt alanları: `id, trackName, artistName, albumName, duration, instrumental, plainLyrics, syncedLyrics`. `instrumental: true` ise panelde `Instrumental` yazar.
- 429'da `Retry-After`'a uy; en fazla saniyede 1 istek. Bulunamayan sonuç 7 gün negatif önbellek.
- Sadece çalan parça için istek atılır; parça bitimine 10 sn kala sıradaki için ön-getirme yapılır.
- Elle arama diyaloğu `/api/search?q=` kullanır.

### 13.3 LRC ayrıştırıcı
`[mm:ss]`, `[mm:ss.xx]`, `[mm:ss.xxx]`; bir satırda birden çok zaman etiketi; meta etiketler `[ar:] [ti:] [al:] [length:] [offset:±ms]`; enhanced LRC kelime zamanları `<mm:ss.xx>`; boş satırlar 22 px boşluk satırı olarak korunur; zamana göre sıralanır. Birim testleri: her biçim, ofset, bozuk satırlar (yoksayılır), UTF-8 BOM, CRLF.

### 13.4 Söz paneli davranışı
- Satır yüksekliği 22 px; yazı boyutu Small 12 / Medium 13 (varsayılan) / Large 15; hizalama Left (varsayılan) / Center.
- Senkron: aktif satır `accent` + Semibold, diğer satırlar `text.secondary`. Enhanced LRC'de aktif satırın geçilmiş kelimeleri `accent`, kalanı `text`.
- Otomatik kaydırma: aktif satır panel yüksekliğinin 1/3'ünde tutulur; satır değişince **anında** konumlanır (animasyon yok). Kullanıcı tekerlekle kaydırınca otomatik kaydırma 5 sn askıya alınır.
- Satıra tıklayınca o satırın zamanına atlar (sadece senkron).
- Sağ tık: Offset +0.5 s · Offset −0.5 s · Reset offset · — · Search lyrics… · Edit lyrics… · Save as .lrc · Embed in tags · Copy · — · Font size ▸ · Alignment ▸ · Reload. Ofset parça başına `lyrics_offsets`'e yazılır; .lrc kaydedilirken `[offset:]` olarak eklenir.
- Düz metin: vurgu yok, sadece elle kaydırma.
- Söz yoksa ortada `No lyrics for this track` (`text.secondary`); aranırken `Searching…`.
- Save as .lrc: ses dosyasının yanına; yazma izni yoksa global söz klasörüne. Embed: senkronsa LRC metni USLT/`LYRICS` olarak (ve ID3'te SYLT), değilse düz metin.

---

## 14. İnternet radyosu

### 14.1 Akış çalma
- WinHTTP ile HTTP/HTTPS akış; `Icy-MetaData: 1` başlığı; yanıttan `icy-metaint`, `icy-name`, `icy-br`, `content-type` okunur; metadata blokları akıştan ayıklanır, `StreamTitle='Artist - Title'` başlık/SMTC/durum çubuğunda gösterilir.
- Codec: MP3, AAC (ADTS), Ogg Vorbis/Opus, FLAC (Symphonia akış kaynağı).
- `.pls`, `.m3u`, `.m3u8` (HLS olmayan) bağlantıları çözülür; HLS akışları desteklenmez ve "HLS streams are not supported" uyarısı verilir.
- Bağlantı koparsa 3 kez (2, 4, 8 sn) yeniden bağlan, sonra dur.
- Playlist'te istasyon bir URL öğesidir (M3U8'de `#EXTINF:-1,<istasyon adı>`); Duration sütununda `—`.
- `File › Add location…` URL ekler.

### 14.2 Radio browser penceresi (radio-browser.info)
- **Sunucu seçimi:** `all.api.radio-browser.info` DNS kaydındaki sunucu listesini al (veya `https://all.api.radio-browser.info/json/servers`), karıştır, ilkini kullan; istek başarısız olursa sıradakine geç. Tek sunucuyu sabit kodlama; liste alınamazsa yedek olarak `de1`, `nl1`, `at1` `.api.radio-browser.info`.
- **User-Agent:** `Lorem/<sürüm>`.
- **Arama:** `GET /json/stations/search?name=&countrycode=&tag=&language=&order=clickcount&reverse=true&hidebroken=true&offset=0&limit=100` (order: clickcount · votes · name · bitrate). Kimlik olarak `stationuuid`, ülke için `countrycode` kullan. Çalmak için `url_resolved`.
- **Tıklama sayacı:** kullanıcı bir istasyonu her başlattığında `GET /json/url/<stationuuid>` gönder.
- **Listeler:** ülke combo'su `/json/countries`, etiket önerileri `/json/tags?order=stationcount&reverse=true&limit=200` (24 saat önbellek).
- **Arayüz (900×560):** üst satır (dolgu 8, aralık 8): arama kutusu (240), Country combo (180), Tag kutusu (160), Order combo (120), Search butonu. Sol 180 px liste: Favorites · Top clicks · Top votes · Recently played. Sağda sonuç listesi, playlist bileşeniyle aynı görünüm: ★ (24, favori aç/kapa) · Name (kalan) · Country (64) · Tags (200) · Codec (64) · Bitrate (64, sağa) · Votes (64, sağa). HLS istasyonlar `text.disabled` ve çift tıklanamaz. Çift tık: çal (aktif playlist'e eklemeden "Radio" geçici playlist'inde). Sağ tık: Play · Add to current playlist · Add to favorites/Remove from favorites · Open homepage · Copy stream URL. Altta durum: `100 stations` / hata mesajı. Favicon indirilmez (RAM).
- Favoriler ve son çalınanlar SQLite'ta.

### 14.3 B ağacında Radio düğümü
Kök seviyesinde `All Music`'in altında `Radio` düğümü: çocukları favori istasyonlar + en sonda `Browse…` (Radio browser penceresini açar). Çift tık çalar.

## 15. Playlist özellikleri
- **Saklama:** `%APPDATA%\Lorem\playlists\<n>.m3u8` (UTF-8, `#EXTM3U`, `#EXTINF`), sıra/ad/aktif sekme/sıralama/sütunlar `playlists.toml`'da. Değişiklikten 2 sn sonra ve çıkışta otomatik kayıt.
- **Sekmeler:** yeni (`Ctrl+N`, şeridin boş yerine çift tık), yeniden adlandır (çift tık veya `F2` → sekme üstünde native EDIT), kapat (orta tık, `Ctrl+W`, sağ tık), sürükleyerek sırala. Sekme sağ tık: New playlist · New autoplaylist… · Rename · Duplicate · Save as… · Remove.
- **Sürükle-bırak:** liste içinde taşıma (ekleme yerinde 2 px `accent` çizgi), Explorer'dan dosya/klasör bırakma (OLE `IDropTarget`, klasörler özyinelemeli), bırakılan konuma ekleme.
- **Undo/redo:** playlist başına 50 adım: ekle, kaldır, taşı, sırala, kırp, yapıştır, remove dead/duplicates.
- **Sıralama:** sütun başlığına tıkla (artan/azalan); playlist fiziksel olarak yeniden sıralanır (geri alınabilir); gruplar ardışık aynı grup anahtarına göre yeniden hesaplanır.
- **Sütunlar:** başlığa sağ tık → onay işaretli liste: Album artist, Date, Genre, Disc, Codec, Bitrate, Sample rate, Rating, Play count, Last played, File name, Path + "Reset columns". Ayırıcıdan sürükleyerek genişlik (min 24), başlığı sürükleyerek sıra. Varsayılan görünür set §7.4/§7.5.
- **Format string motoru (gruplama ve sütunlar):** `%field%` yer tutucuları; `[ … ]` içindeki alanlardan biri boşsa blok tamamen atlanır; `%album artist%` boşsa `%artist%`'e düşer. Gruplama formatı Preferences › Display'den değiştirilebilir; varsayılan `%album artist% – %album%[ (%date%)]`.
- **Yazarak bul:** odaktaki playlist'te yazılan harfler (1 sn tampon) sıralı sütunda (yoksa Title) öneki eşleşen sonraki satıra odaklanır.
- **Pano:** dahili parça referansları + sisteme `CF_HDROP` dosya listesi + `CF_UNICODETEXT` yollar. Yapıştırma `CF_HDROP`, metin yollar ve URL'leri kabul eder.
- **Show in Explorer:** `SHOpenFolderAndSelectItems`.
- **Remove dead items:** arka planda dosya varlık kontrolü; **Remove duplicates:** aynı `path#subsong`.
- **M3U/M3U8/PLS:** içe ve dışa aktarma; göreli yollar desteklenir.
- **Sanal liste:** playlist bellekte sadece parça kimliklerini tutar (`u32`); görünür satırların metinleri kütüphaneden/etiket önbelleğinden LRU ile (en fazla 512 satır) getirilir. 150.000 satırlık playlist kaydırması akıcı olmalı.

---

## 16. Windows ve servis entegrasyonları
- **SMTC:** `ISystemMediaTransportControlsInterop::GetForWindow(hwnd)`; Play/Pause/Next/Previous/Stop butonları; `DisplayUpdater` (Music: title, artist, album artist, album, kapak küçük resmi `InMemoryRandomAccessStream`); `PlaybackStatus`; timeline (konum/süre) seek ve 5 sn'de bir. Medya tuşları buradan gelir.
- **Görev çubuğu:** `ITaskbarList3` küçük resim butonları (Previous, Play/Pause, Next; ikonlar §7.8'den HICON, görev çubuğu temasına göre açık/koyu); ilerleme çubuğu (çalarken normal, duraklatıldığında `TBPF_PAUSED`, durunca kapalı; radyoda kapalı).
- **Tepsi:** `Shell_NotifyIconW`; tooltip `Artist – Title`; sol tık göster/gizle; sağ tık: Play/Pause · Next · Previous · Stop · — · Show Lorem · Exit. Seçenekler: Minimize to tray, Close to tray (varsayılan kapalı).
- **Jump list:** `ICustomDestinationList` görevleri: Play/Pause, Next, Previous, Stop, Open files… → `lorem.exe /playpause` vb.
- **Tek örnek + komut satırı:** isimli mutex `Local\Lorem.SingleInstance`; ikinci örnek argümanları `WM_COPYDATA` ile ilk pencereye yollar ve çıkar. Komutlar: `/play /pause /playpause /stop /next /prev /add <dosyalar> /enqueue <dosyalar>`; argümansız dosyalar = aktif playlist'e ekle ve ilk ekleneni çal.
- **Dosya ilişkilendirme:** kurulumda (Inno Setup) ve Preferences › General › "Register file types" ile (HKCU, yönetici gerekmez). ProgID `Lorem.AudioFile`, fiiller: `open` = "Play in Lorem", `enqueue` = "Enqueue in Lorem" (`SystemFileAssociations\.<ext>\shell\Lorem.Enqueue`). Kaldırmada temizlenir. Değişiklik sonrası `SHChangeNotify(SHCNE_ASSOCCHANGED)`.
- **Global kısayollar:** `RegisterHotKey`; Preferences › Keyboard Shortcuts'ta "Global" kutusu olan bağlamalar. Çakışmada hata satırı gösterilir.
- **Last.fm:** API key/secret derleme zamanında `option_env!("LOREM_LASTFM_KEY")`/`LOREM_LASTFM_SECRET` veya config'ten. Yoksa Preferences'ta bölüm devre dışı ve "API key not set" notu. Masaüstü yetkilendirme: `auth.getToken` → tarayıcıda onay sayfası → kullanıcı "I have authorized" butonuna basar → `auth.getSession`. `track.updateNowPlaying` başlangıçta; `track.scrobble` kural: parça ≥ 30 sn ve %50'si veya 240 sn çalındıysa. İmza: parametreler alfabetik birleştirilip secret eklenmiş metnin MD5'i (BCrypt). Çevrimdışı kuyruk `scrobble_queue`, toplu en fazla 50, üstel yeniden deneme.
- **ListenBrainz:** kullanıcı token'ı Preferences'ta; `GET https://api.listenbrainz.org/1/validate-token`; `POST /1/submit-listens` (`Authorization: Token <token>`), `playing_now` ve `single`; aynı scrobble kuralı ve kuyruk.
- **Discord Rich Presence:** config `discord.client_id` boşsa kapalı. Named pipe `\\.\pipe\discord-ipc-0…9`, çerçeve: opcode (u32 LE) + uzunluk (u32 LE) + JSON; handshake `{"v":1,"client_id":…}`, `SET_ACTIVITY` (details = başlık, state = `by <artist>`, timestamps start/end, mümkünse type 2 "Listening"). Duraklat/durdur'da temizle; pipe yoksa 30 sn'de bir yeniden dene.
- **Güncelleme kontrolü:** açılışta en fazla 24 saatte bir (Preferences'tan kapatılabilir) `GET https://api.github.com/repos/shadesofdeath/lorem/releases/latest`; `tag_name` semver karşılaştırması; yeniyse durum çubuğu sağında `Update available: v0.2.0` (tıklanınca sürüm sayfasını açar). `Help › Check for updates…` elle kontrol + mesaj kutusu. Otomatik indirme/kurulum yok. Repo adı `src/build_info.rs` içinde tek sabit.
- Bütün ağ istekleri `net::Http` trait'i üzerinden (WinHTTP uygulaması + test mock'u), zaman aşımı 10 sn, gzip kabul.

## 17. Ayarlar

### 17.1 Konum ve biçim
- Normal: `%APPDATA%\Lorem\config.toml`, `state.toml`, `playlists\`, `library.db`, `eq\`, `logs\`; önbellek `%LOCALAPPDATA%\Lorem\`.
- Taşınabilir: exe yanında `portable.txt` varsa her şey `<exe klasörü>\data\` altında.
- `config.toml` bozuksa `config.toml.bak` olarak sakla, varsayılanlarla başla, durum çubuğunda bildir.
- Ayarlar hem Preferences'tan hem dosyadan düzenlenebilir; dosya değişirse (`ReadDirectoryChangesW`) yeniden yüklenir.

Örnek şema (bütün anahtarlar varsayılanlarıyla yazılır):
```toml
[general]
language = "auto"            # auto | en | tr
layout = "classic"           # classic | advanced
theme = "system"             # system | light | dark
minimize_to_tray = false
close_to_tray = false
check_updates = true
render = "auto"              # auto | hardware | software

[display]
group_format = "%album artist% – %album%[ (%date%)]"
cursor_follows_playback = true
lyrics_font = "medium"       # small | medium | large
lyrics_align = "left"
tree_view = "artist_album"   # artist_album | genre_artist_album | year_album | folder

[playback]
order = "default"
volume_db = -2.9
replaygain = "smart"         # off | track | album | smart
rg_preamp_db = 0.0
rg_preamp_untagged_db = 0.0
rg_prevent_clipping = true
crossfade_s = 0.0
crossfade_same_album = false
fade_ms = 150
speed = 1.0
resume = true

[output]
device = "default"           # default | cihaz kimliği
exclusive = false
buffer_ms = 100

[dsp]
eq_enabled = false
eq_preset = "Flat"
eq_bands_db = [0,0,0,0,0,0,0,0,0,0]
eq_preamp_db = 0.0

[library]
folders = []
watch = true

[lyrics]
lrclib = true
global_folder = ""
prefetch_next = true

[art]
online = true
cache_mb = 200

[lastfm]
enabled = false
api_key = ""
api_secret = ""
session_key = ""

[listenbrainz]
enabled = false
token = ""

[discord]
enabled = false
client_id = ""

[shortcuts]
# "Ctrl+O" = "file.open"  … bütün komut kimlikleri; global = ["Ctrl+Alt+P:playback.playpause"]
```

### 17.2 Preferences sayfaları
- **General:** Language, Layout, Theme, Minimize/Close to tray, Register file types, Check for updates, Rendering.
- **Display:** Grouping format (önizlemeli), Cursor follows playback, Lyrics font size/alignment, Library tree view.
- **Playback:** ReplayGain modu + preamp'lar + clipping önleme, Crossfade (slider 0–10 s) + aynı albümde, Fade süresi, Resume on startup, Stop after current'ı kalıcı yapma.
- **Output:** Device combo, Exclusive mode, Buffer (slider 50–500 ms), Bit-perfect durumu (salt okunur metin).
- **DSP:** Equalizer aç + "Open equalizer…", Speed (0.50–2.00).
- **Library:** klasör listesi (Add… · Remove · Rescan), Watch for changes, istatistik (`150,000 tracks · 12,034 albums`).
- **Lyrics:** kaynak sırası (sabit, sadece LRCLIB aç/kapa), global söz klasörü, sıradakini önceden getir, önbelleği temizle.
- **Album Art:** çevrimiçi arama aç/kapa, önbellek boyutu, önbelleği temizle.
- **Radio:** son çalınanları temizle, favorileri dışa aktar (M3U8).
- **Integrations:** Last.fm (Connect/Disconnect, durum), ListenBrainz (token + Validate), Discord (client id + aç/kapa).
- **Keyboard Shortcuts:** komut listesi (Command · Shortcut · Global), seç + "Press keys…" ile yakala, Remove, Reset all; çakışma uyarısı.
- **Advanced:** Log level, Open data folder, Reset all settings.

## 18. Yerelleştirme
- Arayüz metinleri `locales/en.toml` ve `locales/tr.toml` (anahtar → metin), `include_str!` ile gömülü; `t!("menu.file")` makrosu; eksik anahtarda İngilizceye düş.
- `language = "auto"` → `GetUserDefaultUILanguage` Türkçe ise tr, değilse en. Dil değişimi yeniden başlatma gerektirmez (yeniden düzenleme).
- Türkçe çevirinin tamamını yaz. Uzun metinler: menüler içeriğe göre genişler; sabit genişlikli alanlarda üç nokta + tooltip.
- Sayı ve tarih biçimi dilden bağımsız (durum çubuğu biçimi §6.3 sabit). Türkçe büyük/küçük harf dönüşümünde `İ/ı` doğru işlenir.

---

## 19. Performans ve RAM bütçesi

Kullanıcı hedefi: **boşta 15 MB**. Ölçüm: `scripts/measure-ram.ps1` → `\Process(lorem)\Working Set - Private` (Görev Yöneticisi "Bellek" sütunu) ve `PrivateMemorySize64`; release derleme; 10 sn bekledikten sonra 3 ölçümün ortalaması.

| Kademe | Senaryo | Hedef (private working set) |
|---|---|---|
| T0 | Açılış, boş playlist, kütüphane yok, durmuş, pencere görünür | ≤ 15 MB |
| T1 | Örnek playlist (46 parça) FLAC çalıyor, kapak görünür | ≤ 22 MB |
| T2 | 150.000 parçalık kütüphane taranmış, B düzeni, ağaç açık, 1.000 parçalık playlist | ≤ 45 MB |
| T3 | Tarama sırasında tepe | ≤ 80 MB; tarama bitince 30 sn içinde T2'ye dönüş |
| Heap | Uygulamanın kendi heap'i (debug'da sayaçlı global allocator ile) T0'da | ≤ 3 MB (kesin şart) |

Kurallar:
- T0 GPU sürücüsünün kullanıcı modu belleği yüzünden aşılırsa yazılım render ile ölç (§5.3), ikisinin sonuçlarını ve seçimini `DECISIONS.md`'ye yaz. "Heap ≤ 3 MB" şartı her durumda geçerli.
- `EmptyWorkingSet`/`SetProcessWorkingSetSize` gibi göstermelik kırpma hilelerini **kullanma**.
- Kapak, söz, radyo listesi, ağaç: sadece görünen veri bellekte. Büyük `Vec`'leri işi bitince `shrink_to_fit`. SQLite önbelleği 2 MB.
- Ses tamponları önceden ayrılır; ses thread'inde ayırma yok.
- Başlangıç süresi: soğuk ≤ 400 ms, sıcak ≤ 150 ms (pencere görünene kadar). Kütüphane ve kapak yükleme açılıştan sonra arka planda.
- CPU: çalarken pencere görünür ≤ %1, küçültülmüşken ≤ %0.5 (tek çekirdek oranı, modern CPU).
- `xtask bench-library 150000`: gerçek dosya olmadan sentetik 150.000 satır üretip ağaç, arama, playlist kaydırma sürelerini ölçer. Tarama hızı için `xtask gen-fixtures --many 5000` ile küçük gerçek dosyalar.
- Her ölçümü `PROGRESS.md`'ye tablo olarak yaz.

## 20. Test ve görsel doğrulama

### 20.1 Birim ve entegrasyon testleri
En az: LRC ayrıştırıcı, CUE ayrıştırıcı, sorgu dili (ayrıştırma + SQL derleme + sonuç), format string motoru, playlist işlemleri + undo/redo, sıralama, M3U/PLS okuma/yazma, config okuma/yazma/bozuk dosya, DSD→PCM (1 kHz sinüs → Goertzel ile frekans ve seviye), her decoder (fixture'dan çözme + süre + seek), gapless (iki parça birleşiminde süreksizlik yok), ReplayGain tarayıcı (EBU Tech 3341: −23 dBFS 1 kHz stereo sinüs ≈ −23.0 LUFS ±0.1), EQ (düz preset = bit-identical), resampler, scrobble kuralı, Last.fm imzası, Discord çerçeve kodlama, radio-browser ve LRCLIB yanıt ayrıştırma (mock), ICY metadata ayıklama, düzen hesapları (§20.3).

### 20.2 Snapshot modu
Uygulama, pencereyi göstermeden aynı çizim kodunu WIC bitmap'e render edip PNG yazan bir modla gelir:
```
lorem.exe --snapshot out.png --layout a|b --theme light|dark --scale 1.0|1.25|1.5|2.0
          --size 1280x769 --fixture demo --state playing|paused|stopped
          [--tab 0..3] [--select 2,5-7] [--focus 3] [--pane list|tree|side]
          [--hover X,Y] [--press X,Y] [--menu context@X,Y | menubar:File | combo:order]
          [--dialog preferences:Output|properties|lyrics-search|radio|equalizer|about|library-search]
```
- `--size` istemci alanıdır: 1280×800 pencere − 31 px başlık çubuğu = 1280×769. Bütün snapshot koordinatları istemci alanına göredir.
- `--fixture demo` = Ek A'daki 5 albüm / 46 parça (dosyasız sanal parçalar), çalan parça Harbour Lights 1:23 / 4:56, seçili ve odaklı parça "Paper Boats", ses −2.9 dB.
- Başlık çubuğu ve gerçek pencere kontrolleri için `scripts/capture-window.ps1`: uygulamayı `--fixture demo` ile başlatır, `PrintWindow(PW_RENDERFULLCONTENT)` ile PNG alır.

### 20.3 Otomatik piksel ve düzen testleri (`tests/visual.rs`)
- Düzen hesapları saf fonksiyonlardır (`ui::layout_a::compute(w, h, state) -> Rects`); her bölmenin dikdörtgeni §7.4/§7.5 değerleriyle **tam** eşleşmeli (1280×800 ve 800×500 için).
- Snapshot pikselleri (istemci alanı 1280×769): örneğin A/light/playing'de seçili satırın ortası `#0078D7`, çalan satır `#FFFFE1`, toolbar alt kenarı y=49'da `#D9D9D9`, durum çubuğu üst kenarı y=747'de `#D9D9D9`, B/dark'ta aktif sekmenin üst 2 px'i `#4DB6AC`.
- Altın görüntüler: her fazın sonunda onaylanan snapshot'lar `tests/golden/` altına; sonraki fazlarda istemeden değişirse test kırılır (bilinçli değişiklikte altın görüntüyü güncelle ve `DECISIONS.md`'ye yaz).

### 20.4 Zorunlu görsel inceleme (her UI fazında, en geç Faz 18'de hepsi)
Her biri için PNG üret, **dosyayı açıp incele**, aşağıdaki kontrol listesini uygula, sorunları düzelt, tekrar al. Sonuçları `docs/snapshots/` altına koy.
- Düzen {A, B} × tema {light, dark} × durum {playing, paused, stopped} (12 adet)
- Boş playlist (A/B × light/dark), sağ tık menüsü açık, menü çubuğu `File` açık, order combo açık
- Satır durumları: hover, çoklu seçim (Ctrl/Shift), seçili + odaklı, liste odakta değil
- Toolbar butonları: hover, basılı, devre dışı (stopped)
- Splitter sınırları: A side panel 200 ve 400, B library 180, right 480; pencere 800×500
- Ölçek 1.25, 1.5, 2.0 (A/light/playing ve B/dark/playing)
- Bütün ek pencereler (§7.7) light + dark
- Türkçe dilde A/light ve B/dark

**Kontrol listesi:** ikonlar 16×16 alanda ortalı ve piksel ızgarasında keskin mi · buton boyutları 24×22 mi · toolbar öğeleri dikeyde ortalı mı · ayırıcılar doğru yerde ve doğru renkte mi · metin taban çizgileri satırlarda tutarlı mı · hiçbir metin kesilmiyor/taşmıyor mu (kırpılan yerde üç nokta var mı) · sütun başlıkları satır hücreleriyle hizalı mı · 1 px çizgiler bulanık değil mi · renkler §7.1 ile birebir mi · boşluklar §7.3–7.5 ile birebir mi · koyu temada açık renkli kalıntı var mı.

---

## 21. Derleme, paketleme, dağıtım

### 21.1 Ön koşullar (sessiz kurulum serbest)
- Rust stable (MSVC), hedefler: `rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc`.
- Visual Studio 2022 Build Tools: MSVC x64/x86 ve ARM64 derleyicileri + Windows SDK. Eksikse: `winget install --id Microsoft.VisualStudio.2022.BuildTools --silent --accept-package-agreements --accept-source-agreements --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.ARM64 --includeRecommended"`.
- Inno Setup 6: `winget install --id JRSoftware.InnoSetup --silent --accept-package-agreements --accept-source-agreements`.
- Git yoksa `winget install --id Git.Git --silent …`.
- Kurulum başarısız olursa o hedefi atla, `DECISIONS.md`'ye yaz, devam et.

### 21.2 Derleme
- `.cargo/config.toml`: üç MSVC hedefi için `rustflags = ["-C", "target-feature=+crt-static"]` (VC runtime gerekmez, tek exe).
- Release profili: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- `res/lorem.manifest`: PerMonitorV2 DPI, Common Controls v6, `activeCodePage` UTF-8, Windows 10/11 supportedOS, `asInvoker`.
- Sürüm bilgisi (`VERSIONINFO`) `Cargo.toml` sürümünden.
- ARM64 derlemesi bu makinede çalıştırılamaz: derlendiğini ve bağlandığını doğrula, çalıştırma testini atla.

### 21.3 Paketler (`cargo xtask package`)
- `dist/Lorem-<sürüm>-<arch>-portable.zip`: `Lorem.exe`, `portable.txt`, `LICENSE`, `THIRD_PARTY_LICENSES.md` (x64, x86, arm64).
- `dist/Lorem-<sürüm>-<arch>-setup.exe`: `installer/lorem.iss` — `{autopf}\Lorem` (x64/arm64 için 64-bit mod), Başlat menüsü kısayolu, isteğe bağlı masaüstü kısayolu, isteğe bağlı dosya ilişkilendirme görevi, kaldırmada ilişkilendirmeleri temizler, kullanıcı verisine (ayarlar, kütüphane, playlist'ler) dokunmaz.
- `dist/RELEASE_NOTES.md` ve SHA-256 özetleri (`dist/SHA256SUMS.txt`). GitHub'a yükleme yapma (kimlik bilgisi yok); dosyalar hazır kalsın.

---

## 22. Faz planı

Her fazın sonunda §0 madde 4 uygulanır. Kabul kriterleri sağlanmadan sonraki faza geçme (takılma kuralı hariç).

| Faz | İçerik | Kabul kriteri |
|---|---|---|
| 0 | Repo, workspace, `.cargo/config.toml`, manifest, `.rc`, logo/ikon (`xtask icon`), LICENSE (GPL-3.0 tam metin), PROGRESS/DECISIONS, `sys` modül iskeleti, logger | Üç hedef de derleniyor; boş pencere açılıyor |
| 1 | Pencere, D2D/DWrite renderer, tema token'ları, DPI, snapshot modu, demo fixture, `layout_a::compute` | Düzen testleri geçiyor; boş A çerçevesi snapshot'ı |
| 2 | A düzeni tam statik çizim: menü çubuğu, toolbar, side panel, sekmeler, playlist, durum çubuğu (light + dark) | §20.4'ün A statik kalemleri incelendi, piksel testleri geçiyor |
| 3 | Etkileşim: hover, tıklama, Ctrl/Shift seçim, odak, sekme, splitter, kaydırma (sanal liste), menü çubuğu + açılır menüler + klavye, sağ tık menüsü, combo | Elle ve snapshot ile bütün durumlar doğrulandı |
| 4 | Ses motoru temeli: Symphonia, WASAPI shared, play/pause/stop/seek/volume, durum/başlık güncellemesi, gapless, order modları, kuyruk, stop after current | Gerçek dosya çalıyor; gapless testi geçiyor |
| 5 | Playlist özellikleri (§15) + kalıcılık + resume | Testler geçiyor; yeniden açılışta durum geri geliyor |
| 6 | Kütüphane (§10): DB, tarama, izleme, sorgu dili, Library search penceresi, otomatik playlist, istatistik, puan | 5.000 dosya taraması; sorgu testleri |
| 7 | B düzeni (§7.5) + ağaç + Layout/Theme geçişi (4 kombinasyon) | §20.4 düzen/tema matrisi incelendi |
| 8 | Etiketler (§11) + Properties + toplu düzenleme + dosya adından etiket | Yazma/okuma gidiş-dönüş testleri |
| 9 | Albüm kapağı (§12) | Yerel + mock çevrimiçi testleri, önbellek |
| 10 | Şarkı sözleri (§13) + A Lyrics penceresi + arama diyaloğu + düzenleyici | LRC testleri; senkron vurgu snapshot'ları |
| 11 | Gelişmiş ses: exclusive, cihaz menüsü + otomatik geçiş, ReplayGain okuma + tarayıcı, resampler, EQ penceresi, crossfade/fade, hız; ek decoder'lar (MF, Opus, WavPack, APE, DSD, CUE) | Her format fixture testi; bit-perfect yolu doğrulandı |
| 12 | İnternet radyosu (§14) | Mock API testleri; gerçek bir istasyon çalındı (ağ varsa) |
| 13 | Windows entegrasyonları (§16 ilk yarı): SMTC, görev çubuğu, tepsi, jump list, tek örnek, dosya ilişkilendirme, global kısayollar | Elle doğrulama listesi `PROGRESS.md`'de |
| 14 | Servisler: Last.fm, ListenBrainz, Discord, güncelleme kontrolü | Mock testleri; anahtarsız durumda devre dışı görünüm |
| 15 | Preferences (§17.2), config izleme, taşınabilir mod, kısayol düzenleyici, About | Bütün sayfalar snapshot'landı |
| 16 | Yerelleştirme (§18) | Türkçe snapshot'lar incelendi, eksik anahtar yok (test) |
| 17 | Performans/RAM (§19) + `bench-library` | Tablo `PROGRESS.md`'de; hedefler veya gerekçeli sapma |
| 18 | Paketleme (§21.3), bütün TODO'lar, §20.4'ün tamamı, son temizlik | `dist/` hazır; `PROGRESS.md` sonunda "PROJE TAMAMLANDI" özeti |

## 23. Karar kuralları (soru sormadan)
1. README ile gerçek çelişirse (API değişmiş, crate özelliği yok): kısıtlara uyan en yakın alternatifi seç, `DECISIONS.md`'ye yaz.
2. Tasarım değerinde boşluk varsa: en yakın benzer bileşenin değerini kullan; yeni renk icat etme.
3. Performans ile özellik çatışırsa: özelliği koru, uygulamayı tembel/sanal hale getir.
4. Lisans şüphesi: kullanma.
5. Win32 davranış seçimi: Windows'un yerleşik uygulamalarının (Explorer, eski Media Player) varsayılan davranışını taklit et.
6. Bir özellik bu makinede test edilemiyorsa (ARM64, Discord kurulu değil, ağ yok): mock testleriyle doğrula, elle test edilemediğini `PROGRESS.md`'ye yaz.
7. Hata mesajları kısa, İngilizce (çevirili), durum çubuğunda 5 sn; kritik hatalar (`config` yazılamıyor, ses cihazı yok) mesaj kutusu.
8. Çökme yok: panikler `panic = "abort"` olduğundan, panik olabilecek her yeri `Result` ile yönet; `unwrap()` sadece testlerde.

---

## Ek A — Demo fixture verisi
Albüm kapakları 100×100 viewBox'ta çizilen soyut şekillerdir (zemin + daire + bant + çizgi; değerler: zemin, daire `cx,cy,r,renk`, bant `x,y,w,h,renk`, çizgi `x,y,w,h,renk`).

| # | Album artist – Album (Yıl) | Tür | Codec / kbps / Hz / bit | Kapak |
|---|---|---|---|---|
| 1 | Northern Static – Low Tide Radio (2019) | Indie Rock | FLAC / 1411 / 44100 / 16 | `#22394A`; daire 50,56,22 `#E2B866`; bant 0,62,100,38 `#182A38`; çizgi 0,62,100,1.5 `#3C5A70` |
| 2 | Mara Velden – Glass Orchard (2021) | Dream Pop | FLAC / 2116 / 96000 / 24 | `#D8E2D0`; 36,42,20 `#8FB08A`; 58,18,26,64 `#3F5E4A`; 10,86,80,2 `#3F5E4A` |
| 3 | The Quiet Engines – Signal Path (2016) | Post-Rock | MP3 / 320 / 44100 / — | `#1C1C1C`; 72,28,9 `#E0583F`; 0,50,100,3 `#E6E6E6`; 0,58,100,1 `#6A6A6A` |
| 4 | Ilse Corva – Paper Satellites (2023) | Electronic | FLAC / 1036 / 48000 / 24 | `#EEE6D8`; 50,48,28 `#2E4A78`; 14,46,72,5 `#EEE6D8`; 64,20,6,6 `#C2553A` |
| 5 | Halvard Trio – Winter Sessions (2014) | Jazz | AAC / 256 / 44100 / — | `#8EA4B3`; 28,26,7 `#F7F8F9`; 0,64,100,36 `#EEF1F3`; 0,64,100,1.5 `#6F8796` |

Parçalar (süre saniye):
1. Harbour Lights 296 · Static Bloom 221 · Paper Boats 252 · Undertow 303 · Long Wave 208 · Fog Signal 287 · Lighthouse Keeper 235 · Saltwater Hymn 260 · Weather Report 197 · Low Tide Radio 362
2. Cold Fruit 228 · Orchard Gate 245 · Mirror Season 216 · Thin Branches 269 · Glasshouse 311 · Late Pollen 202 · Frost Line 254 · Quiet Harvest 238 · Glass Orchard 400
3. Ignition 134 · Carrier Wave 337 · Relay 288 · Copper Lines 372 · Interference 239 · Dead Air 106 · Phase Shift 441 · Ground Loop 273 · Feedback Season 305 · Low Frequency 224 · Signal Path 498
4. Launch Window 212 · Paper Satellites 258 · Orbit Decay 306 · Night Shift Telemetry 281 · Mission Garden 233 · Apogee 267 · Soft Landing 219 · Afterglow Protocol 375
5. First Snow 342 · Kitchen Window 378 · Slow Thaw 295 · Blue Hour 424 · Woodsmoke 327 · Black Ice Waltz 276 · Lantern 411 · Coda for February 238

Playlist sekmeleri: **Default** (46 parça, toplam 3:37:23) · **Late Night** (albüm 2 + 5) · **Jazz** (albüm 5) · **New Playlist** (boş).

B ağacı ek sanatçıları (kütüphanede olup playlist'te olmayan): Aster Lane (Porch Light 2017, Small Hours 2020) · Halvard Trio (+ Live at Nordlys 2017) · Ilse Corva (+ Telemetry EP 2020) · Kestrel & Vane (Field Recordings 2018) · Mara Velden (+ Undergrowth 2018) · Northern Static (+ Coastline Demos 2016) · Odd Meridian (Quiet Machines 2022) · Sela Moor (North Facing 2019, Tidewater 2015) · The Quiet Engines (+ Cold Start 2012). Toplam 9 sanatçı, 16 albüm; varsayılan açık: Northern Static, Mara Velden; seçili düğüm: Low Tide Radio.

## Ek B — Demo senkron söz (`Harbour Lights.lrc`, özgün metin)
```
[ar:Northern Static]
[ti:Harbour Lights]
[al:Low Tide Radio]
[00:12.00]Salt on the window, the kettle’s low hum
[00:19.00]counting the ferries that never quite come
[00:27.00]the radio crackles a coastline away
[00:34.00]somebody’s weather, somebody’s day
[00:52.00]Harbour lights, harbour lights
[00:58.00]keep the long night company
[01:05.00]I’ve been leaving every night
[01:11.00]but the tide keeps finding me
[01:24.00]Rope on the bollard, a gull on the rail
[01:31.00]postcards I write but I never mail
[01:39.00]the late forecast reads like a prayer
[01:46.00]Dogger and Fisher, nobody there
[01:58.00]Harbour lights, harbour lights
[02:04.00]keep the long night company
[02:11.00]I’ve been leaving every night
[02:17.00]but the tide keeps finding me
[02:40.00]And if the fog comes in for good
[02:47.00]I’ll learn the foghorn’s name
[02:55.00]and answer every time it calls
[03:02.00]in a voice that sounds the same
[03:30.00]Harbour lights, harbour lights
[03:36.00]keep the long night company
[03:43.00]I’ve been leaving every night
[03:49.00]but the tide keeps finding me
[04:20.00](salt on the window)
[04:31.00](the kettle’s low hum)
```
1:23'te aktif satır "but the tide keeps finding me" olmalıdır (snapshot kontrolü).

## Ek C — Kesintisiz çalıştırma (kullanıcı için not)
Ajan Claude Code ise, izin sorularında takılmaması için repo kökünde `.claude/settings.local.json`:
```json
{
  "permissions": {
    "defaultMode": "acceptEdits",
    "allow": [
      "Bash(cargo *)", "Bash(rustup *)", "Bash(git *)", "Bash(powershell *)", "Bash(pwsh *)",
      "Bash(winget install *)", "Bash(iscc *)",
      "WebFetch", "WebSearch"
    ],
    "deny": ["Bash(git push *)"]
  }
}
```
Dosyayı elle oluşturduysan `.gitignore`'a ekle. Başlatma: repo klasöründe `claude` → "README.md'yi baştan sona oku ve Faz 0'dan başlayarak uygula."
