# MyCue — Blood geçiş planı

Blood 0.0.23 (`#d1b78d0b`) ve Blood Anything 0.5.0 ile 26 Aralık 2026 tarihinde mevcut çalışma ağacında statik analiz ve CLI incelemesi yapıldı. Ağır build, uygulama çalıştırma veya benchmark yapılmadı.

## Analiz özeti

| Kapsam | Dosya | Satır |
| --- | ---: | ---: |
| Repo genelinde ham `blood-anything analyze` | 5.535 (`scanned_files`: 8.003) | 7.860.833 |
| Ham dil kırılımı (JS / TS / Rust / Py / Sh / Swift / Rb) | — | 7.364.260 / 479.043 / 13.328 / 2.378 / 1.283 / 505 / 36 |
| Filtrelenmiş uygulama kaynakları | 1.433 | 506.779 |
| Ses ve STT | 102 | 26.485 |
| Bağlam motoru | 68 | 23.145 |
| LLM yardımcıları | 196 | 57.350 |
| RAG | 57 | 16.423 |
| Auto Answer | 1 | 457 |
| Renderer yardımcıları | 165 | 31.328 |
| Native Rust | 35 | 13.328 |

Filtrelenmiş tarama `electron/`, `src/` ve `native-module/src/` içindeki JS/TS/Rust/Swift kaynaklarını kapsadı. Ham `blood-anything analyze` çıktısındaki 25 maddelik otomatik `plan` dizisi 1–4 satırlık `.d.mts` tip deklarasyon dosyalarına takıldığı için `blood-anything` repo genelinde otomatik planlayıcı olarak değil, **birim bazlı diferansiyel doğrulama aracı** (`bridge → record → build → diff → canary → mutate → fuzz → gate → report`) olarak kullanılmalıdır.

> **Çalışma ağacı notu (26 Aralık 2026):** Repo üzerinde henüz commit edilmemiş **391 upstream değişikliği** (213 değiştirilmiş/silinmiş, 178 yeni dosya) bulunuyor. Blood port aşamasına geçmeden önce oracle'ın kaymaması için bu değişikliklerin temiz bir commit/branch ile sabitlenmesi önerilir.

## Blood 0.0.23 Değerlendirmesi ve Bilinen Kısıtlar

Sistemde doğrulanan araçlar: `blood 0.0.23`, `blood-anything 0.5.0`, `clang`, `cargo 1.100.0`, `node v26.15.1`, `python3 3.12.0`, `go 1.27.4` (yalnızca `php` eksik).

### Kullanılabilir yerleşik Blood paketleri

- **UI & macOS:** `ui`, `ui.app`, `ui.desktop`, `ui.inbox` / `ui.inbox.darwin` (arka plan sonuçlarını UI thread'ine taşıma), `objc` (Core Audio / ScreenCaptureKit / AppKit interop)
- **Veri & Ağ:** `bsqlite` / `sql.sqlite`, `http` (HTTP/1.1, HTTP/2, SSE, WebSocket), `http.tls` / `tls`, `mcp` / `mcp.stdio` *(early)*, `jsonrpc` *(early)*
- **Metin & AI yardımcıları:** `regex`, `fuzzy`, `grammar` (model çıktısını JSON Schema/regex/EBNF'ye kısıtlama), `syntax` (10 dil), `math.tex`, `svg`, `image`, `motion`, `cache` *(early)*, `schedule`, `ratelimit` *(early)*, `verify` (property test / model checking)

### Kritik sınırlamalar ve tuzaklar

- **Pre-alpha:** 1.0 öncesi geriye dönük uyumluluk garantisi yok; ownership checker'da bilinen boşluklar mevcut.
- **Denetlenmemiş kripto/TLS:** `tls` / `http.tls` henüz güvenlik denetiminden geçmedi; BYOK API anahtarları ve OAuth için olgun bir native TLS istemcisi/adaptörü kullanılmalı.
- **Dil boşlukları:** `dyn` yok, associated type yok, import sistemi yok (tam yol yazılır), `String`/`Substring` yok (`str` ve `Bytes` var).
- **UTF-8 sınırı (`utf8_boundary` trap):** `s[a..b]` çok baytlı karakteri bölerse runtime trap fırlatır. Türkçe ve çok dilli (CJK/Unicode) transkriptlerde indeksleme yerine byte/codepoint güvenli yardımcılar ve kapsamlı Unicode testleri zorunludur.
- **Windows masaüstü olgunluğu:** `ui.desktop` Windows'ta şu an yalnızca **dialog ve link** destekler (tray/dock/bildirim yoktur).
- **Vektör veritabanı boşluğu:** `bsqlite` mevcut, ancak **`sqlite-vec` karşılığı yoktur**.
- **Yerel ML runtime boşluğu:** Blood içinde ONNX / Whisper inference runtime yoktur; ayrı yardımcı süreç gerekir.

## Hedef mimari ve eksik bileşen envanteri

- **Blood çekirdeği:** transcript olayları, STT filtreleri, soru seçimi, bağlam oluşturma, BM25/retrieval, prompt kuralları ve toplantı durum makinesi.
- **Mevcut Rust `native-module` (C ABI üzerinden korunacak):**
  - Ses yakalama: `speaker/core_audio.rs`, `speaker/sck.rs`, `speaker/process_output.rs`, `speaker/windows.rs`, `microphone.rs`, `capture_thread.rs`, `silence_suppression.rs`, `vad.rs`, `resampler.rs`
  - **Global kısayollar & klavye hook'ları:** `keyboard_tap.rs` (macOS CGEventTap), `keyboard_hook_windows.rs` (Windows low-level hook), `app_chord.rs`, `edit_shortcut.rs`
  - **Aktif pencere screenshot & ekran algılama:** `front_windows.rs`, `front_window_rules.rs`, `cf_text.rs`, `capture_exclusion.rs`, `display_mirror.rs`, `src/lib/activeWindowShot.mjs`
  - **Toplantı algılama & takvim sinyalleri:** `calendar_events.rs`, `call_tree.rs`, `meeting_signals.rs`
  - **Stealth / pencere gizleme:** `stealth_window.rs`, `no_activate_window.rs` (`NSWindowSharingNone` / `WDA_EXCLUDEFROMCAPTURE`)
- **Yerel ML yardımcı süreçleri:** `electron/utils/modelWorkerHost.ts` + `workerHostPort.ts` modeliyle izole worker süreçleri (Whisper/Cohere/Parakeet/Nemotron STT, `multilingual-e5-small` embedding, `ms-marco-MiniLM-L-6-v2` reranker, `smart-turn-v3.1` VAD).
- **Veri & vektör katmanı:** `bsqlite` / `sql.sqlite` adaptörü + `sqlite-vec` yerine ya C ABI uzantısı ya da ayrı küçük vektör indeksi (HNSW/flat SIMD via `blas`). Mevcut SQLite şeması için geri alınabilir export/import/migrasyon.
- **Güvenli kimlik deposu:** `keytar` / `CredentialsManager` yerine macOS Keychain ve Windows Credential Manager / DPAPI adaptörleri.
- **Ağ & yan sunucular:** TLS için olgun adaptör; **Phone Mirror** (WebSocket), **Browser Extension bridge**, **MCP server / Local API** (`mcp` *(early)*) ve **Google/Outlook OAuth** akışları.
- **Overlay zengin içerik çizimi:** `syntax` (10 dil), `math.tex` ve `svg` Blood'da mevcut; **Mermaid / diyagram layout motoru** ve geniş dil sözdizimi renklendirme (Prism/highlight eşdeğeri) için ayrı strateji gerekir.
- **Dağıtım & yaşam döngüsü:** `electron/update/`, kod imzalama, macOS notarization, Windows signing, installer ve tekil örnek kilidi (`secondInstanceGate.ts`).

## Aşama 1 — Diferansiyel doğrulama pilotu

| Sıra | Kaynak | Davranış | Durum |
| --- | --- | --- | --- |
| 1 | `electron/audio/whisper/hallucinationFilter.ts` | STT uydurma kelime, ünlem, köşeli etiket ve Unicode filtreleri | **PASS** (`blood/hallucination-filter`, 8.6 KB, 56/56 diff, 11/11 gate) |
| 2 | `electron/context-intelligence/retrieval/bm25.ts` | Belge sıralaması, skor, boş belge ve Unicode | **22/23 bit-birebir** (`blood/bm25`, 12.1 KB, 16/16 held-out diff PASS; `case-18`: `std.f64.ln` 1-ULP farkı) |
| 3 | `electron/audio/openaiTranscriptTurnCoalescer.ts` | Parçalı transcript olaylarını birleştirme | **PASS** (`blood/turn-coalescer`, 6.5 KB, 9/9 diff + fuzz düzeltmesi) |
| 4 | `electron/llm/triggerGate.ts` | Cevap tetikleme koşulları | **PASS** (`blood/trigger-gate`, 3.9 KB, 10/10 diff, 16/16 held-out PASS) |
| 5 | `electron/llm/pressQuestionCompletion.ts` | Tamamlanan soru ve takip akışı | **PASS** (`blood/press-question-completion`, 5.9 KB, 12/12 diff + null guard) |
| 6 | `electron/rag/TranscriptPreprocessor.ts` | Arama için transkript hazırlığı | **PASS** (`blood/transcript-preprocessor`, 14.1 KB, 11/11 diff + noktalama/tip guard) |

Her modülde:
1. `blood-anything bridge` ile birim iskeleti oluştur.
2. Mevcut fonksiyonu deterministik + Türkçe/Unicode/CJK kenar vakalarıyla kaydet (`record`).
3. Blood implementasyonunu yaz (`src/port.blood`, sıfır `unsafe`, açık etkiler).
4. `build`, `diff`, `canary`, `mutate`, `fuzz` ve `gate` ile doğrula; `report` ile raporla.
5. Kayıtlar gerçek görüşme içeriği veya API anahtarı içermemeli.

## Aşama 2 — Çekirdek toplantı ve prompt akışı

- `electron/context-intelligence/question/` ve `generation/` modüllerini ve yeni `electron/llm/promptSystem.ts` / `designClarifyFirst.ts` / `lastYearFix.ts` / `weekdayFix.ts` kurallarını aşamalı taşı.
- `electron/services/autoAnswer/index.ts` için saat, zamanlayıcı, LLM turn judge ve barge-in olaylarını deterministik servisler olarak tanımla; sentetik diyaloglarla karar, iptal, cooldown ve tekrarları doğrula.
- RAG embedding boyut/sağlık kontrollerini ve BM25'i Blood'a taşı; ONNX inference ve vektör aramasını sınır adaptörü olarak bırak.
- Hata/teşhis (`electron/diagnostics/`, `gpuFallback.ts`, `appleSiliconNotice.ts`) ve toplantı notu olaylarını aynı protokolde test et.

## Aşama 3 — Native macOS prototipi

1. `ui` + `ui.inbox.darwin` + `objc` ile sürüklenebilir, kullanıcı kontrollü native overlay.
2. Mevcut Rust `native-module` (Core Audio / ScreenCaptureKit / `process_output.rs`, `keyboard_tap.rs`, `front_windows.rs`, `capture_exclusion.rs`) ile C ABI üzerinden zaman damgalı PCM, kısayol ve hata olayları.
3. AirPods / kaynak değişimi ve gerçek Zoom, Meet, Teams toplantılarında doğrulama.
4. Olgun TLS adaptörüyle 1 BYOK STT + 1 LLM streaming akışı ve toplantı notu (timeout, iptal, kopma senaryoları).
5. Ekran paylaşımı / tam ekran gizleme (`NSWindowSharingNone`) davranışını uygulama bazında gözlemleme (her uygulamada garanti varsayılmaz).

## Aşama 4 — Geçiş ve Windows

- Native UI prototipi doğrulanırsa ayarlar, geçmiş, modlar, profil (`Profile Intelligence`, `Role Insight`, `Negotiation Coaching`), takvim, Phone Mirror, extension köprüsü ve erişilebilirliği sırayla ekle.
- Yerel model süreçlerini izole yardımcı süreçlerle bağla; model RAM'i ve dağıtım boyutunu ölç.
- Windows için `ui.desktop` eksikleri (tray/bildirim), `keyboard_hook_windows.rs`, WASAPI ve `WDA_EXCLUDEFROMCAPTURE` davranışını ayrı fiziksel Windows testleriyle doğrula.
- İmzalama, notarization, auto-update ve geri alınabilir SQLite veri migrasyonu tamamlandıktan sonra Electron'u kaldırma kararını ölçümlere göre ver.

## Başarı kriterleri

- Pilot fonksiyonlarda kaydedilmiş + Türkçe/Unicode + ek diferansiyel testlerde %100 eşdeğer davranış (`gate` geçti).
- İki kanallı ses, global kısayol, aktif pencere yakalama ve cevap streaming akışının gerçek uygulamalarda doğrulanması.
- Başlangıç süresi, overlay gecikmesi, RAM, CPU, binary boyutu ve artımlı derleme sürelerinin aynı senaryoda ölçülmesi.
- Her birimde sıfır `unsafe`, açık `needs`/`fails` etkileri ve `blood-anything` doğrulama raporu.

## Kaynaklar

- [Blood](https://github.com/anomalyco/blood)
- [Blood FFI](https://github.com/anomalyco/blood/blob/dev/docs/guide/ffi.md)
- [Blood Windows durumu](https://github.com/anomalyco/blood/blob/dev/docs/windows-bootstrap.md)
- [Blood Anything](https://github.com/agnogad/blood-anything)
- [Microsoft pencere paylaşımı koruması](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowdisplayaffinity)
