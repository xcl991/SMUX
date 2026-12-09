# SMUX

**SYSTEM MONITORING UNIVERSAL X-TION**

Panel self-hosted untuk memantau VPS Linux. Dashboard menampilkan CPU, RAM, kapasitas partisi root, laju unduh dan unggah, serta uptime. Pilih grafik untuk 15 menit atau 1 jam.

SMUX dikompilasi menjadi satu biner Rust dengan aset web tertanam. Kolektor membaca `/proc` dan menjalankan `df` setiap lima detik. Riwayat dibatasi 720 sampel di RAM dan dimulai ulang saat proses restart. Statistik jaringan menjumlahkan antarmuka non-loopback, sehingga bridge dan antarmuka virtual dapat menghitung lalu lintas yang sama. Versi ini memantau host Linux tempat SMUX berjalan. Perbandingan penggunaan sumber daya dengan panel Go memerlukan benchmark pada kondisi yang setara.

## Jalankan di Linux

Pasang Rust 1.70 atau lebih baru dan pastikan `df` tersedia di `/usr/bin/df`.

```sh
cargo test --locked
cargo build --release --locked
./target/release/smux
```

Buka `http://127.0.0.1:8080`. Ubah port melalui `SMUX_BIND=127.0.0.1:8081` bila diperlukan. Endpoint `/healthz` memeriksa respons HTTP dan `/api/samples` menyediakan riwayat JSON.

## Jalankan sebagai layanan systemd

```sh
sudo install -m 0755 target/release/smux /usr/local/bin/smux
sudo install -m 0644 deploy/smux.service /etc/systemd/system/smux.service
sudo systemctl daemon-reload
sudo systemctl enable --now smux
sudo systemctl status smux
curl -fsS http://127.0.0.1:8080/healthz
```

Untuk akses privat dari komputer lain, buka tunnel SSH lalu akses `http://127.0.0.1:8080` di browser lokal.

```sh
ssh -N -L 8080:127.0.0.1:8080 USER@SERVER
```

Untuk akses melalui domain, arahkan reverse proxy ke `127.0.0.1:8080` dan terapkan HTTPS serta autentikasi pada semua rute. SMUX membatasi alamat bind ke loopback dan mengandalkan tunnel atau reverse proxy untuk autentikasi.

## Referensi

- [Beszel](https://github.com/henrygd/beszel) untuk pemantauan ringan dan riwayat metrik
- [Komari](https://github.com/komari-monitor/komari) untuk ringkasan server yang mudah dipindai
- [Nezha](https://github.com/nezhahq/nezha) untuk pemantauan self-hosted
