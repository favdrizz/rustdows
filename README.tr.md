<p align="center"><img src="assets/logo.svg" alt="Rustdows" width="112"></p>

<h1 align="center">Rustdows</h1>

<p align="center"><b>Rust ile sıfırdan inşa edilmiş, hızlı ve modern Windows kabuğu.</b><br>.NET yok, Electron yok — tek parça <code>Rustdows-Setup.exe</code> ile sınırsız yenileme hızlı görev çubuğu, Oxid cam dock, Explorer değişimi, NTFS arama, Görev Yöneticisi ve Ayarlar.</p>

<p align="center">
  <a href="README.md">English</a> ·
  <b>Türkçe</b> ·
  <a href="https://github.com/favdrizz/Rustdows/releases/latest">İndir</a> ·
  <a href="CHANGELOG.md">Değişiklik Günlüğü</a> ·
  <a href="https://github.com/favdrizz/Rustdows/issues">Sorun Bildir</a> ·
  <a href="NOTICE">Katkılar ve Lisans</a>
</p>

<p align="center"><img src="docs/screenshots/setup.png" alt="Rustdows Kurulum sihirbazı" width="680"></p>

---

## Öne Çıkanlar

- **Sınırsız FPS / VSync senkron animasyonlar** — `DwmFlush()` + donanım `QueryPerformanceCounter` ile tüm bileşenlerde akıcı, gecikmesiz çizim (60 Hz veya 180 Hz sınırı yok).
- **Windows 10 & Windows 11 kurulum sihirbazı** — `Rustdows-Setup.exe` üzerinden:
  - **Windows 10** (sol hizalı koyu görev çubuğu) veya **Windows 11** (ortalanmış Fluent+ çubuk) profili.
  - **Tam kurulum (Önerilen)**, **Güvenli kurulum (Sistem değiştirmez)** veya **Kendin seç (Özel kurulum)**.
  - İsteğe bağlı kutucuklar: **Oxid (Apple Cam Dock)**, **rust-explorer** kabuk değişimi, **FrameRust** duvar kâğıtları.
- **Wallpaper Engine dostu** — Varsayılan kurulum duvar kâğıdına dokunmaz. Wallpaper Engine (`wallpaper64.exe`, `wallpaper32.exe`, `webwallpaper32.exe`) açıkken `rs-wallpaper`, `rs-shell` ve FrameRust köprüsü otomatik olarak kenara çekilir.
- **4K uyumlu duvar kâğıtları (isteğe bağlı)** — Seçildiğinde monitörün gerçek fiziksel çözünürlüğüne göre (1080p, 1440p, ultrawide, 4K) statik ve canlı sahneler üretir.
- **Ekran alıntısı & fotoğraf düzenleme** — `topbar --clip` ve yerleşik `photoview --edit` düzenleyici.
- **Zorla silme desteği** — `rust-explorer` kilitli dosya ve klasörleri güvenli şekilde kaldırır.
- **Tamamen geri alınabilir** — Değiştirilen ayarlar kaydedilir ve kaldırıldığında geri yüklenir.

## Kurulum & Kaldırma

- **Kurulum:** [GitHub Releases](https://github.com/favdrizz/Rustdows/releases/latest) sayfasından `Rustdows-Setup.exe` dosyasını indirip yönetici olarak çalıştır.
- **Kaldırma:**
  - `Rustdows-Setup.exe` → **Rustdows'u kaldır** → **Hepsini kaldır**
  - **Ayarlar → Uygulamalar → Yüklü uygulamalar → Rustdows → Kaldır**
  - Yönetici PowerShell: `& "C:\Program Files\Rustdows\Rustdows.exe" rollback --yes`

## Kaynaktan Derleme

```powershell
git clone https://github.com/favdrizz/Rustdows.git
cd Rustdows
powershell -ExecutionPolicy Bypass -File scripts\build-all.ps1
powershell -ExecutionPolicy Bypass -File scripts\check.ps1
```

## Lisans ve Teşekkür

[@favdrizz](https://github.com/favdrizz) tarafından sürdürülür ve **MIT OR Apache-2.0** lisansıyla dağıtılır ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).  
Üçüncü taraf ve temel proje atıfları [NOTICE](NOTICE) ve [CONTRIBUTORS.md](CONTRIBUTORS.md) dosyalarında yer alır.
