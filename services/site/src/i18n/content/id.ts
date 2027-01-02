import type { ContentOverlay } from "./source"

export const content: ContentOverlay = {
  "products": {
    "desktop": {
      "body": "Sesi, tab, diff, peramban bawaan, dan ekstensi di macOS, Windows, dan Linux.",
      "action": "Unduh"
    },
    "terminal": {
      "body": "UI terminal cepat yang berfungsi di shell, editor, atau server jarak jauh apa pun.",
      "action": "Instal"
    },
    "mobile": {
      "body": "Mulai, arahkan, dan setujui sesi dari ponsel Anda, di mana pun Anda berada.",
      "action": "Unduh"
    },
    "sdk": {
      "body": "Kendalikan OpenCode dari skrip, job CI, dan alat Anda sendiri.",
      "action": "Baca dokumentasi"
    },
    "mini": {
      "body": "Antarmuka terminal minimal. Balasan tercetak ke scrollback Anda, dengan satu prompt di bawah.",
      "action": "Instal"
    },
    "ai": {
      "body": "Satu API untuk model AI apa pun, dalam TypeScript atau Rust.",
      "action": "Baca dokumentasi"
    }
  },
  "productDetails": {
    "desktop": {
      "title": "OpenCode | Aplikasi desktop untuk macOS, Windows, dan Linux",
      "description": "Jalankan agen OpenCode sebanyak yang Anda mau secara paralel, lihat setiap perubahan di peramban di sampingnya, dan lanjutkan di perangkat apa pun. Untuk macOS, Windows, dan Linux.",
      "intro": "Jalankan beberapa agen sekaligus, masing-masing sesi di tabnya sendiri. Tinjau setiap perubahan sebagai diff, beri komentar di baris mana pun, dan periksa hasilnya di peramban bawaan. Untuk macOS, Windows, dan Linux.",
      "showcase": {
        "parallel-agents": {
          "title": "Agen paralel",
          "body": "Mulai agen sebanyak yang Anda mau dan biarkan semuanya bekerja secara paralel. Berpindah di antaranya saat selesai."
        },
        "see-it-in-the-browser": {
          "title": "Lihat di peramban",
          "body": "Aplikasi Anda terbuka di peramban di samping agen, jadi Anda berdua melihat setiap perubahan masuk."
        },
        "on-every-device": {
          "title": "Di semua perangkat",
          "body": "Mulai agen di semua perangkat Anda, dan lanjutkan dari aplikasi desktop, terminal, atau ponsel."
        },
        "extend-it": {
          "title": "Perluas",
          "body": "Hubungkan alat dan layanan Anda agar agen dapat bekerja dengan apa pun. Atau minta OpenCode membuat plugin untuk dirinya sendiri, dengan UI sendiri di sidebar."
        }
      }
    },
    "terminal": {
      "title": "OpenCode | UI terminal untuk agen pengodean sumber terbuka",
      "description": "UI terminal cepat untuk OpenCode yang berfungsi di shell, editor, atau server jarak jauh apa pun. Jelaskan apa yang Anda mau, lihat setiap suntingan sebagai diff, dan setujui perintah.",
      "intro": "UI terminal cepat yang berfungsi di shell, editor, atau server jarak jauh apa pun. Jelaskan keinginan Anda dengan kata sederhana, saksikan setiap suntingan masuk sebagai diff, dan pilih perintah mana yang berjalan sendiri.",
      "features": {
        "any-terminal": {
          "title": "Semua terminal",
          "body": "Berfungsi di shell apa pun, di terminal editor Anda, atau di server jarak jauh."
        },
        "diffs-in-the-timeline": {
          "title": "Diff di linimasa",
          "body": "Lihat setiap suntingan sebagai diff di linimasa, saat agen melakukannya."
        },
        "pick-up-later": {
          "title": "Lanjutkan nanti",
          "body": "Lanjutkan sesi terakhir dengan -c, atau sesi mana pun dengan -s."
        },
        "one-off-runs": {
          "title": "Sekali jalan",
          "body": "opencode run mengirim satu pesan dan mencetak balasannya."
        },
        "agents-and-commands": {
          "title": "Agen dan perintah",
          "body": "Ganti agen dengan shift+tab dan buka semua perintah dengan ctrl+p."
        },
        "auto-approve": {
          "title": "Setujui otomatis",
          "body": "Jalankan dengan --auto untuk mengizinkan setiap tindakan yang belum Anda tolak."
        },
        "any-server": {
          "title": "Semua server",
          "body": "Hubungkan ke server OpenCode lewat URL dengan --server."
        },
        "usage-stats": {
          "title": "Statistik penggunaan",
          "body": "opencode stats menampilkan statistik penggunaan yang dapat dibagikan."
        }
      },
      "showcase": {
        "ask-in-plain-words": {
          "title": "Tanya dengan kata sederhana",
          "body": "Ketik yang Anda mau, dan agen menunjukkan rencananya saat bekerja."
        },
        "approve-what-runs": {
          "title": "Setujui yang berjalan",
          "body": "Suntingan tampil sebagai diff, dan perintah menunggu izin Anda."
        },
        "make-it-yours": {
          "title": "Jadikan milik Anda",
          "body": "Ganti tema dengan satu tombol, dari bawaan ke tokyonight dan lainnya."
        },
        "mini": {
          "title": "Mini",
          "body": "Jalankan opencode mini dan balasan tercetak ke scrollback Anda sendiri."
        }
      }
    },
    "mobile": {
      "title": "OpenCode | Mobile, sesi pengodean Anda di ponsel",
      "description": "Mulai dan arahkan sesi OpenCode dari ponsel Anda. Bicara dengan agen saat berjalan di komputer Anda.",
      "intro": "Mulai dan arahkan sesi dari ponsel Anda, di mana pun Anda berada. Telepon sesi dan bicara dengan agen, atau buka sesi mana pun untuk melanjutkan dari tempat Anda berhenti, semuanya di OpenCode yang berjalan di komputer Anda sendiri.",
      "showcase": {
        "voice": {
          "title": "Suara",
          "body": "Telepon sesi dan katakan yang Anda butuhkan. Agen menjawab dengan suara."
        },
        "sessions": {
          "title": "Sesi",
          "body": "Buka sesi mana pun untuk melihat posisinya, lalu lanjutkan dari tempat Anda berhenti."
        },
        "results": {
          "title": "Hasil",
          "body": "Panggilan memberi tahu apa yang berubah setelah pekerjaan yang Anda minta selesai."
        }
      }
    },
    "sdk": {
      "title": "OpenCode | SDK TypeScript untuk skrip, job CI, dan alat",
      "description": "Kendalikan OpenCode dari skrip, job CI, dan alat Anda sendiri. Klien TypeScript bertipe membuat sesi, mengirim prompt, dan men-stream setiap peristiwa saat terjadi.",
      "intro": "Kendalikan OpenCode dari skrip, job CI, dan alat Anda sendiri. SDK menjalankan OpenCode di dalam proses Anda, dengan konfigurasi dan model Anda, dan klien bertipenya membuat sesi, mengirim prompt, serta men-stream setiap peristiwa.",
      "features": {
        "typescript-client": {
          "title": "Klien TypeScript",
          "body": "Permintaan dan peristiwa bertipe, nilai yang sama dengan @opencode/client."
        },
        "sessions-from-code": {
          "title": "Sesi dari kode",
          "body": "Buat sesi dan kirim prompt dari skrip apa pun."
        },
        "any-model": {
          "title": "Semua model",
          "body": "Memakai model apa pun yang dimiliki penyiapan OpenCode Anda."
        },
        "npm-or-bun": {
          "title": "npm atau bun",
          "body": "Instal dengan npm i @opencode/sdk atau bun add @opencode/sdk."
        },
        "in-process-host": {
          "title": "Host dalam proses",
          "body": "Menjalankan OpenCode di memori, tanpa lompatan jaringan."
        },
        "your-plugins": {
          "title": "Plugin Anda",
          "body": "Berikan plugin Anda sendiri saat membuat host dalam proses."
        },
        "promise-or-effect": {
          "title": "Promise atau Effect",
          "body": "API Promise dan API Effect dengan nilai yang sama."
        },
        "cloudflare-workers": {
          "title": "Cloudflare Workers",
          "body": "Jalankan OpenCode di dalam Cloudflare Durable Object di Workers."
        }
      },
      "showcase": {
        "fix-ci-from-code": {
          "title": "Perbaiki CI dari kode",
          "body": "Skrip singkat meminta OpenCode memperbaiki tes yang gagal, lalu menjalankannya lagi."
        },
        "follow-every-step": {
          "title": "Ikuti setiap langkah",
          "body": "Stream peristiwa untuk melihat setiap alat yang dipanggil agen, saat terjadi."
        },
        "build-your-own-tools": {
          "title": "Bangun alat Anda sendiri",
          "body": "Hubungkan OpenCode ke bot, dasbor, dan alur kerja dengan beberapa baris."
        },
        "in-your-process": {
          "title": "Di proses Anda",
          "body": "Menjalankan OpenCode di dalam proses Anda, dengan konfigurasi dan model Anda."
        }
      }
    },
    "mini": {
      "title": "OpenCode | Mini, antarmuka terminal minimal untuk agen",
      "description": "Mini menjalankan OpenCode di antarmuka terminal minimal. Balasan tercetak ke scrollback terminal Anda sendiri, dan hanya prompt serta baris status yang tersisa di bawah.",
      "intro": "Antarmuka terminal minimal untuk OpenCode. Jalankan opencode mini dan balasan tercetak langsung ke scrollback terminal Anda sendiri, jadi Anda dapat menggulir, mencari, dan menyalinnya seperti keluaran lainnya. Hanya prompt dan baris status yang tetap di bawah.",
      "features": {
        "your-scrollback": {
          "title": "Scrollback Anda",
          "body": "Balasan menjadi riwayat terminal biasa."
        },
        "one-prompt": {
          "title": "Satu prompt",
          "body": "Agen, model, konteks, dan biaya dalam satu baris status."
        },
        "permissions": {
          "title": "Izin",
          "body": "Izinkan suntingan dan perintah dari area prompt."
        },
        "how-much-shows": {
          "title": "Seberapa banyak tampil",
          "body": "Tenang, bawaan, atau semua, untuk pemikiran dan keluaran alat."
        },
        "pick-up-later": {
          "title": "Lanjutkan nanti",
          "body": "Lanjutkan sesi terakhir dengan -c, atau sesi mana pun dengan -s."
        },
        "same-opencode": {
          "title": "OpenCode yang sama",
          "body": "Server, agen, dan model yang sama dengan aplikasi lain."
        },
        "agents": {
          "title": "Agen",
          "body": "Ganti agen langsung dari prompt."
        },
        "compact": {
          "title": "Ringkas",
          "body": "Ciutkan sesi panjang dengan /compact."
        }
      }
    },
    "ai": {
      "title": "OpenCode | Satu API untuk model AI apa pun di TypeScript dan Rust",
      "description": "Pakai model AI apa pun melalui satu API, di TypeScript atau Rust. Panggil model bahasa, alat, dan media dengan Promise biasa, Effect, atau crate Rust.",
      "intro": "Pakai model AI apa pun melalui satu API, di TypeScript atau Rust."
    }
  },
  "extensionCard": {
    "name": "Ekstensi",
    "body": "Pakai OpenCode di VS Code, atau di Zed dan editor lain melalui ACP.",
    "action": "Instal"
  },
  "extensions": {
    "browse": {
      "body": "Biarkan agen memakai peramban asli Anda.",
      "title": "OpenCode | Browse, peramban asli Anda untuk agen pengodean",
      "description": "Browse memungkinkan OpenCode dan klien MCP lain memakai peramban asli Anda. Agen membaca, mengklik, mengetik, mengambil tangkapan layar, merekam tab, dan menyerahkan login serta 2FA kembali kepada Anda.",
      "intro": "Server MCP dan ekstensi Chromium yang memungkinkan agen Anda memakai peramban asli Anda, dengan tab, login, dan ekstensi Anda. Mereka membuka tab di latar belakang, dikelompokkan agar tidak mengganggu, serta membaca halaman, mengklik, mengetik, mengambil tangkapan layar, dan merekam tab. Saat giliran Anda, untuk login, prompt 2FA, atau pembayaran, mereka menyerahkan tab kembali kepada Anda dan melanjutkan setelah Anda mengeklik Lanjutkan.",
      "features": {
        "your-real-browser": {
          "title": "Peramban asli Anda",
          "body": "Chrome, Edge, Brave, Arc, Helium, Vivaldi, Opera, dan Chromium."
        },
        "out-of-your-way": {
          "title": "Tidak mengganggu",
          "body": "Tab agen terbuka di latar belakang, dalam grup yang diciutkan."
        },
        "handoffs": {
          "title": "Serah terima",
          "body": "Lakukan langkah login atau 2FA sendiri, lalu klik Lanjutkan."
        },
        "lend-a-tab": {
          "title": "Pinjamkan tab",
          "body": "Klik tombol bilah alat untuk memberikan tab yang Anda buka kepada agen."
        },
        "record-and-capture": {
          "title": "Rekam dan tangkap",
          "body": "Tangkapan layar, rekaman tab, dan lalu lintas jaringan."
        },
        "any-mcp-client": {
          "title": "Semua klien MCP",
          "body": "OpenCode, Claude Code, Cursor, Codex, Zed, dan banyak lagi."
        },
        "all-your-logins": {
          "title": "Semua login Anda",
          "body": "Agen memakai situs tempat Anda sudah masuk. Tanpa kunci, tanpa penyiapan."
        },
        "allowed-sites": {
          "title": "Situs yang diizinkan",
          "body": "Jaga tab agen tetap di situs yang Anda sebutkan."
        }
      },
      "install": "Instal [ekstensi Chrome] terlebih dahulu. Langkah ini memandu Anda melalui sisa langkah. Untuk menginstal CLI secara langsung (Anda seharusnya tidak perlu melakukannya), gunakan salah satu perintah ini."
    }
  },
  "apps": {
    "browse": {
      "category": "Kontrol peramban untuk agen",
      "body": "Biarkan agen Anda memakai peramban asli Anda, dengan login dan tab Anda."
    },
    "hex": {
      "category": "Dikte suara",
      "body": "Dikte suara di perangkat untuk aplikasi apa pun."
    },
    "opentunnel": {
      "category": "Tunnel lokal",
      "body": "URL HTTPS publik untuk aplikasi lokal."
    },
    "opentui": {
      "category": "Pustaka",
      "body": "Pustaka untuk antarmuka pengguna terminal."
    }
  },
  "getStarted": {
    "title": "Mulai",
    "lead": "Cara termudah untuk memulai adalah mengunduh OpenCode dan memakai model gratis. Tidak perlu akun. Untuk lebih banyak, bawa langganan Anda sendiri atau pakai OpenCode Go.",
    "phrases": {
      "download-opencode": {
        "text": "unduh OpenCode"
      },
      "free-models": {
        "text": "model gratis"
      },
      "your-own-subscription": {
        "text": "langganan Anda sendiri"
      },
      "a-subscription-you-already-have": {
        "text": "langganan yang sudah Anda miliki"
      }
    },
    "steps": {
      "download": {
        "title": "Unduh",
        "line": "Desktop, terminal, atau seluler."
      },
      "use-free-models": {
        "title": "Pakai model gratis",
        "line": "OpenCode hadir dengan sejumlah model gratis. Tidak perlu akun."
      },
      "add-more-models": {
        "title": "Tambah lebih banyak model",
        "line": "Bawa langganan Anda sendiri, atau pakai model terkurasi OpenCode Go mulai $10/bulan."
      }
    },
    "sentence": "Unduh OpenCode, mulai dengan model gratis, dan bawa langganan Anda sendiri atau OpenCode Go saat ingin lebih."
  },
  "byos": {
    "title": "Bawa langganan Anda sendiri",
    "headline": "Pakai langganan yang sudah Anda miliki.",
    "line": "Masuk dengan ChatGPT Plus atau Pro atau GitHub Copilot. Atau pakai langganan OpenCode.",
    "yours": {
      "label": "Langganan Anda"
    },
    "planLinks": [
      "Langganan OpenCode"
    ],
    "ours": {
      "label": "Paket OpenCode"
    }
  },
  "brand": {
    "hero": {
      "copy": {
        "text": "Aturan untuk agen",
        "copied": "Aturan disalin"
      }
    },
    "naming": {
      "title": "Penamaan",
      "body": "Tulis OpenCode sebagai satu kata, dengan O kapital dan C kapital. Jangan menulis Opencode, Open Code, OpenCode AI, atau Open-Code.",
      "code": "Gunakan `opencode` huruf kecil hanya di kode dan nama paket, seperti `opencode-figma` atau `@acme/opencode-plugin`."
    },
    "families": {
      "logo": {
        "title": "Logo",
        "body": "Logo tersendiri, untuk ikon aplikasi, avatar, dan ruang kecil lainnya. Versi persegi menambahkan padding untuk tempat yang memotong menjadi persegi.",
        "assets": {
          "light": {
            "name": "Terang"
          },
          "dark": {
            "name": "Gelap"
          },
          "square-light": {
            "name": "Persegi, terang"
          },
          "square-dark": {
            "name": "Persegi, gelap"
          }
        }
      },
      "wordmark": {
        "title": "Wordmark",
        "body": "Nama lengkap dalam bentuk huruf OpenCode. Pakai di mana pun ada ruang untuk mengeja namanya.",
        "assets": {
          "light": {
            "name": "Terang"
          },
          "dark": {
            "name": "Gelap"
          }
        }
      },
      "simple-wordmark": {
        "title": "Wordmark sederhana",
        "body": "Versi satu warna dari wordmark, untuk cetak, bordir, dan tempat yang hanya mengizinkan satu warna.",
        "assets": {
          "light": {
            "name": "Terang"
          },
          "dark": {
            "name": "Gelap"
          }
        }
      }
    },
    "icons": {
      "title": "Avatar",
      "body": "Avatar persegi 1024px untuk Slack, Discord, GitHub, dan profil lainnya. Latar memenuhi seluruh persegi dan logo berada jauh di dalam lingkaran, jadi tetap aman saat dipotong bulat.",
      "items": {
        "dark": {
          "name": "Gelap"
        },
        "light": {
          "name": "Terang"
        }
      }
    },
    "colors": {
      "title": "Warna",
      "body": "Logo dan wordmark memakai satu tinta pada tiga opasitas, dengan tinta lebih terang untuk latar gelap. Nilai di bawah adalah warna dalam berkas standar. Gunakan hanya untuk logo dan wordmark, bukan untuk teks atau latar lain. Klik nilai untuk menyalinnya.",
      "palettes": {
        "light": {
          "name": "Terang",
          "swatches": {
            "ink": {
              "name": "Tinta",
              "use": "Garis tepi logo dan huruf “code”."
            },
            "ink-70": {
              "name": "Tinta 70%",
              "use": "Huruf “open”.",
              "ink": "Tinta dengan opasitas 70%."
            },
            "ink-20": {
              "name": "Tinta 20%",
              "use": "Bayangan dalam logo.",
              "ink": "Tinta dengan opasitas 20%."
            }
          }
        },
        "dark": {
          "name": "Gelap",
          "swatches": {
            "ink": {
              "name": "Tinta",
              "use": "Garis tepi logo dan huruf “code”."
            },
            "ink-72": {
              "name": "Tinta 72%",
              "use": "Huruf “open”.",
              "ink": "Tinta dengan opasitas 72%."
            },
            "ink-28": {
              "name": "Tinta 28%",
              "use": "Bayangan dalam logo.",
              "ink": "Tinta dengan opasitas 28%."
            }
          }
        }
      }
    },
    "variants": {
      "title": "Varian",
      "body": "Pilih versi yang menjaga logo tetap jelas di latar Anda, gelap di latar terang dan terang di latar gelap. Logo dan wordmark adalah berkas terpisah, jadi gunakan salah satunya.",
      "groups": {
        "default": {
          "name": "Bawaan",
          "body": "Logo yang dipakai hampir di semua tempat. Bayangan dalamnya transparan: di putih atau hitam tampil persis seperti abu-abu dua nada, dan di foto, gradien, serta warna, latar terlihat menembus.",
          "rows": {
            "logo": {
              "title": "Logo",
              "tiles": {
                "dark": {
                  "name": "Gelap"
                },
                "light": {
                  "name": "Terang"
                }
              }
            },
            "wordmark": {
              "title": "Wordmark",
              "tiles": {
                "dark": {
                  "name": "Gelap"
                },
                "light": {
                  "name": "Terang"
                }
              }
            }
          }
        },
        "simple": {
          "name": "Sederhana",
          "body": "Satu warna, dengan counter terbuka dan tanpa bayangan dalam. Gunakan di latar berwarna rata, untuk cetak satu warna, dan di mana pun Anda tidak dapat memakai abu-abu: gelap sederhana di warna terang, terang sederhana di warna gelap.",
          "rows": {
            "wordmark": {
              "title": "Wordmark",
              "tiles": {
                "dark": {
                  "name": "Gelap"
                },
                "light": {
                  "name": "Terang"
                }
              }
            }
          }
        }
      }
    },
    "usage": {
      "title": "Penggunaan",
      "body": "Gunakan versi terang di latar terang dan versi gelap di latar gelap. Logo dan wordmark terpisah, jadi gunakan salah satunya, jangan pernah keduanya bersamaan.",
      "stroke": {
        "title": "Satu garis",
        "body": "Aturan jarak di halaman ini diukur dalam garis. Satu garis adalah ketebalan garis tepi logo, seperempat lebarnya, jadi logo selebar 4 garis dan setinggi 5 garis."
      },
      "clearSpace": {
        "title": "Ruang kosong",
        "body": "Sisakan setidaknya dua garis ruang di setiap sisi logo dan wordmark. Untuk logo, satu garis adalah ketebalan garis tepinya, seperempat lebarnya; untuk wordmark, itu ketebalan hurufnya, sepertujuh tingginya."
      },
      "pixels": {
        "title": "Piksel utuh",
        "body": "Proporsi logo tetap 4:5, dan satu garis adalah seperempat lebarnya. Skalakan dalam langkah 4 × 5px, agar setiap tepi dan setiap garis jatuh di piksel utuh.",
        "do": "menjaga setiap tepi dan garis 4px di piksel utuh.",
        "dont": "mengubah ukuran logo di luar 4:5, atau tepinya jatuh di antara piksel dan buram.",
        "sizes": {
          "logo": {
            "title": "Logo"
          },
          "wordmark": {
            "title": "Wordmark"
          }
        }
      },
      "minimumTitle": "Ukuran minimum",
      "minimum": {
        "logo": {
          "title": "Logo",
          "body": "Minimal 16 × 20px, dengan garis 4px. Lebih kecil dari itu akan buram."
        },
        "wordmark": {
          "title": "Wordmark",
          "body": "Minimal 117 × 21px, dengan garis 3px. Lebih kecil dari itu akan buram."
        }
      }
    },
    "donts": {
      "title": "Jangan",
      "body": "Kesalahan umum yang harus dihindari saat memakai logo dan wordmark.",
      "examples": {
        "two-tone": {
          "caption": "mewarnai ulang logo dengan warna baru."
        },
        "bright": {
          "caption": "memakai satu warna cerah."
        },
        "gradient": {
          "caption": "mengisi logo dengan gradien."
        },
        "inverted": {
          "caption": "menukar nadanya."
        },
        "stretch": {
          "caption": "meregangkan atau memipihkan logo."
        },
        "shadow": {
          "caption": "menambahkan bayangan jatuh."
        },
        "glow": {
          "caption": "menambahkan pendar atau garis tepi."
        },
        "lockup": {
          "caption": "menaruh kata lain di samping logo."
        },
        "low-contrast": {
          "caption": "memakai abu-abu berkontras rendah di atas abu-abu."
        },
        "color": {
          "caption": "menaruh logo abu-abu dua nada di latar berwarna, tempat abu-abunya menjadi keruh."
        }
      }
    },
    "integrations": {
      "title": "Integrasi",
      "body": "Plugin, penyedia, dan alat yang berfungsi dengan OpenCode, serta proyek yang dibangun dengannya, dapat menyebutkannya. Gunakan lencana atau lockup mitra, dan beri nama proyek Anda agar jelas itu milik Anda.",
      "badges": {
        "body": "Pasang lencana di README, dokumentasi, atau situs Anda dan tautkan ke opencode.ai. Pilih berkas terang atau gelap sesuai latar Anda (HTML beralih sendiri), dan jangan ubah warna atau teksnya.",
        "sizes": "Setiap gaya tersedia dalam 20, 32, dan 44px (Shields hanya 20px), sebagai SVG dan PNG 2×.",
        "mono": "Setiap berkas juga tersedia dengan teks OpenMono. Tambahkan -mono sebelum ekstensi, seperti opencode-works-with-a-light-20-mono.svg, atau -mono-caps untuk OpenMono huruf kapital.",
        "groups": {
          "works-with": {
            "title": "Berfungsi dengan",
            "alt": "Berfungsi dengan OpenCode",
            "body": "Untuk plugin, penyedia, dan alat yang berjalan dengan OpenCode."
          },
          "built-with": {
            "title": "Dibangun dengan",
            "alt": "Dibangun dengan OpenCode",
            "body": "Untuk proyek yang dibuat dengan OpenCode."
          }
        },
        "styles": {
          "a": {
            "name": "Bingkai"
          },
          "c": {
            "name": "Sel"
          },
          "f": {
            "name": "Padat"
          },
          "g": {
            "name": "Shields"
          }
        }
      },
      "lockup": {
        "title": "Lockup mitra",
        "body": "Tempatkan logo OpenCode dan logo mitra berdampingan, dengan × di antaranya. Sisakan 3 garis ruang di setiap sisi ×, sesuaikan ukuran logo mitra agar tampak setinggi logo OpenCode, dan jaga ruang kosong di sekitar seluruh lockup."
      },
      "naming": {
        "title": "Menamai proyek Anda",
        "body": "Awali dengan nama Anda sendiri, agar jelas proyek itu milik Anda.",
        "rule": "Tulis `Linear for OpenCode` atau beri nama paket `opencode-linear`. Jangan tulis `OpenCode Linear` atau `Linear by OpenCode`."
      }
    },
    "trademarks": {
      "title": "Merek dagang",
      "body": "OpenCode dan logo OpenCode adalah merek dagang Anomaly. Jangan memakainya untuk menyiratkan bahwa Anomaly mendukung atau mensponsori Anda, dalam nama produk atau perusahaan Anda, atau pada merchandise tanpa izin.",
      "contact": {
        "before": "Untuk pertanyaan, kirim email ",
        "after": "."
      }
    }
  },
  "press": {
    "title": "OpenCode | Kit pers dengan fakta perusahaan dan aset merek",
    "description": "Kit pers OpenCode, dengan fakta tentang OpenCode dan Anomaly, perusahaan di baliknya, plus logo dan wordmark untuk diunduh serta kontak untuk pertanyaan pers.",
    "hero": {
      "title": "Pers",
      "body": "Fakta, aset merek, dan kontak untuk menulis tentang OpenCode dan Anomaly."
    },
    "company": {
      "title": "Tentang Anomaly",
      "lead": "Anomaly adalah perusahaan di balik OpenCode. Anomaly membangun alat sumber terbuka untuk pengembang.",
      "more": "Proyek lain termasuk SST dan OpenTUI, semuanya sumber terbuka di [GitHub](github).",
      "projects": {
        "opencode": {
          "name": "OpenCode",
          "body": "Agen pengodean sumber terbuka, dengan aplikasi untuk desktop, terminal, dan seluler, serta SDK. Berlisensi MIT, 220.000+ bintang GitHub."
        },
        "sst": {
          "name": "SST",
          "body": "Kerangka kerja untuk membangun aplikasi full-stack di infrastruktur Anda sendiri. Berlisensi MIT, sumber terbuka sejak 2020, dengan lebih dari 26.000 bintang GitHub."
        },
        "opentui": {
          "name": "OpenTUI",
          "body": "Pustaka untuk UI terminal dalam TypeScript, React, atau Solid, dengan inti dalam Zig. OpenCode memakainya di produksi. Lebih dari 13.000 bintang GitHub."
        },
        "models-dev": {
          "name": "Models.dev",
          "body": "Basis data sumber terbuka berisi spesifikasi, harga, dan kemampuan model AI, dengan API publik. Mencantumkan 8.900+ model dari 200+ penyedia."
        },
        "hex": {
          "name": "Hex",
          "body": "Dikte suara untuk Mac, Windows, dan Linux. Hex mentranskripsi di perangkat Anda dan menempelkannya ke aplikasi apa pun, jadi audio tidak pernah meninggalkannya."
        },
        "opentunnel": {
          "name": "OpenTunnel",
          "body": "CLI dan SDK yang memberi aplikasi di mesin Anda URL HTTPS publik. TLS berakhir di mesin Anda, jadi relay tidak pernah melihat plaintext."
        }
      },
      "learnMore": "Untuk mempelajari lebih lanjut, kunjungi [anoma.ly](site)."
    },
    "about": {
      "title": "Tentang OpenCode",
      "body": "Deskripsi OpenCode dan produknya dalam versi panjang dan pendek, siap disalin.",
      "boilerplate": {
        "long": "OpenCode adalah agen pengodean sumber terbuka. Tersedia sebagai aplikasi desktop, UI terminal, aplikasi seluler, dan SDK, serta berfungsi dengan model dari penyedia mana pun, termasuk Claude, GPT, dan Gemini. OpenCode berlisensi MIT dan dibuat oleh Anomaly. OpenCode memiliki lebih dari 220.000 bintang GitHub dan lebih dari 1.000 kontributor, serta dipakai lebih dari 22 juta pengembang setiap bulan.",
        "short": "OpenCode adalah agen pengodean sumber terbuka dari Anomaly, dengan aplikasi untuk desktop, terminal, dan seluler, serta SDK."
      },
      "products": {
        "opencode-console": {
          "name": "OpenCode Console",
          "long": "OpenCode Console adalah aplikasi web tempat pengembang dan tim membeli serta mengelola akses model AI untuk OpenCode dan agen pengodean lain. Console menawarkan inferensi bayar sesuai penggunaan untuk model frontier dan berbobot terbuka, ditagih per permintaan dari kredit prabayar, serta langganan OpenCode Go. Tim mendapatkan ruang kerja dengan peran Member, Admin, dan Owner, batas pengeluaran ruang kerja dan per pengguna, single sign-on dengan Okta, Microsoft Entra ID, atau Google Workspace, dan SCIM. Console mendukung lebih dari 30 penyedia, jadi tim dapat menghubungkan akun penyedia yang sudah mereka miliki, dan inferensinya sendiri bersifat opsional. Tersedia di opencode.ai/console.",
          "short": "OpenCode Console adalah aplikasi web Anomaly untuk akses model AI bayar sesuai penggunaan, langganan OpenCode Go, dan kontrol tim seperti anggaran dan single sign-on."
        },
        "opencode-go": {
          "name": "OpenCode Go",
          "long": "OpenCode Go adalah langganan untuk pengembang yang menginginkan harga bulanan tetap untuk model pengodean. Go berharga $10/bulan, Go Plus berharga $40/bulan dengan batas lebih tinggi, dan Go Teams berharga $20/bulan per anggota. Setiap paket mencakup kumpulan model terkurasi yang diuji untuk pengodean agentik. Batas penggunaan adalah jumlah dolar bulanan untuk setiap model, dengan jatah bergulir 5 jam dan mingguan sebesar 20% dan 50% dari batas bulanan. Pelanggan dapat menambah kredit, beralih ke saldo bayar sesuai penggunaan, dan berhenti kapan saja. Go berfungsi dengan OpenCode dan agen lain. Tersedia di opencode.ai/console/go.",
          "short": "OpenCode Go adalah langganan bulanan dari Anomaly yang memberi pengembang batas penggunaan bulanan pada kumpulan model pengodean terkurasi, mulai $10/bulan."
        },
        "opencode-data": {
          "name": "OpenCode Data",
          "long": "OpenCode Data adalah dasbor publik yang menunjukkan model AI mana yang dipakai pengembang di OpenCode dan bagaimana komposisinya berubah seiring waktu. Dasbor ini menerbitkan papan peringkat model teratas, penggunaan token, biaya sesi dan token, rasio cache, pangsa pasar, dan rincian per negara. Angkanya diagregasi setiap jam, dengan hari dan minggu dalam UTC. Jumlah pengguna dan sesi bersifat perkiraan, dan biaya memakai harga daftar dari katalog model OpenCode. Jurnalis dapat mengutipnya sebagai OpenCode Data (opencode.ai/data) dengan waktu pembaruan yang ditampilkan di halaman.",
          "short": "OpenCode Data adalah dasbor publik di opencode.ai/data yang memeringkat model AI berdasarkan penggunaan nyata di OpenCode, dengan token, biaya, dan pangsa pasar yang diperbarui setiap jam."
        }
      }
    },
    "facts": {
      "title": "Sekilas",
      "items": {
        "license": {
          "label": "Lisensi"
        },
        "first-release": {
          "label": "Rilis pertama"
        },
        "made-by": {
          "label": "Dibuat oleh"
        }
      }
    },
    "milestones": {
      "title": "Tonggak pencapaian",
      "items": {
        "first-release-v0-0-1": {
          "date": "Apr 2025",
          "text": "Rilis pertama, v0.0.1"
        },
        "1-million-downloads": {
          "date": "Okt 2025",
          "text": "1 juta+ unduhan"
        },
        "opencode-1-0": {
          "date": "Okt 2025",
          "text": "OpenCode 1.0"
        },
        "desktop-app-ships": {
          "date": "Des 2025",
          "text": "Aplikasi desktop dirilis"
        },
        "10-million-downloads": {
          "date": "Jan 2026",
          "text": "10 juta+ unduhan"
        },
        "opencode-2-0": {
          "date": "Sep 2026",
          "text": "OpenCode 2.0"
        },
        "220-000-github-stars": {
          "date": "Nov 2026",
          "text": "220.000+ bintang GitHub"
        }
      }
    },
    "news": {
      "title": "Rilis terbaru",
      "intro": "OpenCode sering merilis. Berikut rilis terbaru dengan fitur baru.",
      "changelog": {
        "text": "Changelog lengkap"
      },
      "feed": {
        "text": "Umpan RSS"
      }
    },
    "media": {
      "title": "Media",
      "intro": "Tangkapan layar dan video pendek setiap aplikasi, direkam dari produk asli. Anda dapat memakainya untuk menulis tentang OpenCode.",
      "note": "Semua tangkapan memakai tema gelap. Tangkapan layar dan poster adalah JPG hingga 1920 × 1080, atau 1080 × 1350 dalam orientasi potret. Video adalah klip MP4 tanpa suara.",
      "products": {
        "desktop": {
          "name": "Desktop",
          "items": {
            "locked-landscape": {
              "title": "Film Desktop"
            },
            "frame-1": {
              "title": "Tangkapan Desktop 1"
            },
            "frame-2": {
              "title": "Tangkapan Desktop 2"
            },
            "frame-3": {
              "title": "Tangkapan Desktop 3"
            },
            "frame-4": {
              "title": "Tangkapan Desktop 4"
            },
            "feature-1": {
              "title": "Agen paralel"
            },
            "feature-2": {
              "title": "Lihat di peramban"
            },
            "feature-3": {
              "title": "Di semua perangkat"
            },
            "locked-portrait": {
              "title": "Film Desktop, potret"
            }
          }
        },
        "terminal": {
          "name": "Terminal",
          "items": {
            "locked-landscape": {
              "title": "Film Terminal"
            },
            "frame-1": {
              "title": "Tangkapan Terminal 1"
            },
            "frame-2": {
              "title": "Tangkapan Terminal 2"
            },
            "frame-3": {
              "title": "Tangkapan Terminal 3"
            },
            "frame-4": {
              "title": "Tangkapan Terminal 4"
            },
            "feature-1": {
              "title": "Tanya dengan kata sederhana"
            },
            "feature-2": {
              "title": "Setujui yang berjalan"
            },
            "feature-3": {
              "title": "Jadikan milik Anda"
            },
            "locked-portrait": {
              "title": "Film Terminal, potret"
            }
          }
        },
        "mobile": {
          "name": "Mobile",
          "items": {
            "locked-landscape": {
              "title": "Film Mobile"
            },
            "frame-1": {
              "title": "Tangkapan Mobile 1"
            },
            "frame-2": {
              "title": "Tangkapan Mobile 2"
            },
            "frame-3": {
              "title": "Tangkapan Mobile 3"
            },
            "feature-1": {
              "title": "Suara"
            },
            "feature-2": {
              "title": "Sesi"
            },
            "feature-3": {
              "title": "Hasil"
            },
            "locked-portrait": {
              "title": "Film Mobile, potret"
            }
          }
        },
        "sdk": {
          "name": "SDK",
          "items": {
            "locked-landscape": {
              "title": "Film SDK"
            },
            "frame-1": {
              "title": "Tangkapan SDK 1"
            },
            "frame-2": {
              "title": "Tangkapan SDK 2"
            },
            "frame-3": {
              "title": "Tangkapan SDK 3"
            },
            "frame-4": {
              "title": "Tangkapan SDK 4"
            },
            "feature-1": {
              "title": "Perbaiki CI dari kode"
            },
            "feature-2": {
              "title": "Ikuti setiap langkah"
            },
            "feature-3": {
              "title": "Bangun alat Anda sendiri"
            },
            "locked-portrait": {
              "title": "Film SDK, potret"
            }
          }
        }
      }
    },
    "people": {
      "title": "Orang"
    },
    "anomalyLogo": {
      "title": "Logo Anomaly",
      "body": "Tanda dan wordmark Anomaly, dalam hitam dan putih. PNG lebarnya 2048 px.",
      "assets": {
        "mark-black": {
          "name": "Tanda, hitam"
        },
        "mark-white": {
          "name": "Tanda, putih"
        },
        "wordmark-black": {
          "name": "Wordmark, hitam"
        },
        "wordmark-white": {
          "name": "Wordmark, putih"
        }
      },
      "avatars": {
        "body": "Avatar persegi untuk X, GitHub, Slack, LinkedIn, dan profil lainnya. Tanda berada jauh di dalam lingkaran, jadi tetap aman saat dipotong bulat. PNG lebarnya 1024 dan 400 px.",
        "items": {
          "avatar-dark": {
            "name": "Avatar, gelap"
          },
          "avatar-light": {
            "name": "Avatar, terang"
          }
        }
      },
      "all": {
        "text": "Unduh semua"
      }
    },
    "coverage": {
      "title": "Liputan"
    },
    "brand": {
      "title": "Merek",
      "before": "Unduh logo dan wordmark OpenCode dalam satu berkas ZIP. Untuk berkas individual, varian, dan aturan penggunaan, buka ",
      "link": {
        "text": "halaman Merek"
      },
      "after": ".",
      "usage": "Anda dapat memakai berkas ini untuk menulis tentang OpenCode. Jangan mengubahnya, dan jangan menyiratkan bahwa OpenCode mendukung karya Anda."
    },
    "product": {
      "title": "Produk",
      "items": {
        "desktop": {
          "name": "Desktop",
          "body": "Jalankan beberapa agen sekaligus, masing-masing di tabnya sendiri, di macOS, Windows, dan Linux. Tinjau setiap perubahan sebagai diff dan lihat pratinjaunya."
        },
        "terminal": {
          "name": "Terminal",
          "body": "UI terminal yang berfungsi di shell, editor, atau server jarak jauh apa pun. Lihat setiap suntingan sebagai diff dan pilih perintah mana yang berjalan sendiri."
        },
        "mobile": {
          "name": "Mobile",
          "body": "Aplikasi OpenCode terbaru. Telepon sesi untuk berbicara dengan agen, lalu tinjau dan setujui perubahannya dari ponsel Anda, di mana pun Anda berada."
        },
        "sdk": {
          "name": "SDK",
          "body": "Klien TypeScript bertipe untuk skrip, job CI, dan alat Anda sendiri. Buat sesi, kirim prompt, dan stream setiap peristiwa saat tiba."
        }
      }
    },
    "contact": {
      "title": "Kontak",
      "items": {
        "press": {
          "title": "Pers",
          "body": "Untuk jurnalis dan analis. Kami hanya membalas permintaan media.",
          "links": {
            "press-anoma-ly": {
              "text": "press@anoma.ly"
            }
          }
        },
        "support": {
          "title": "Dukungan",
          "body": "Untuk bantuan dengan OpenCode, buka issue atau tanyakan ke komunitas. Untuk pertanyaan akun dan penagihan, kirim email kepada kami.",
          "links": {
            "github-issues": {
              "text": "Issue GitHub"
            },
            "discord": {
              "text": "Discord"
            },
            "help-anoma-ly": {
              "text": "help@anoma.ly"
            }
          }
        },
        "security": {
          "title": "Keamanan",
          "body": "Laporkan kerentanan melalui GitHub. Jika tidak ada balasan dalam 6 hari kerja, kirim email kepada kami.",
          "links": {
            "report-a-vulnerability": {
              "text": "Laporkan kerentanan"
            },
            "security-anoma-ly": {
              "text": "security@anoma.ly"
            }
          }
        }
      }
    }
  },
  "download": {
    "terminal": {
      "installs": {
        "curl": {
          "name": "Skrip"
        }
      }
    },
    "extensions": {
      "title": "Ekstensi"
    }
  },
  "productDownloads": {
    "terminal": {
      "commands": {
        "curl": {
          "name": "Skrip"
        }
      }
    },
    "sdk": {
      "more": {
        "label": "Baca dokumentasi SDK"
      }
    },
    "mini": {
      "lead": "Mini hadir bersama CLI OpenCode. Instal dengan salah satu perintah ini, lalu jalankan opencode mini.",
      "commands": {
        "curl": {
          "name": "Skrip"
        }
      }
    }
  },
  "pair": {
    "title": "Hubungkan ponsel Anda",
    "cardTitle": "Pasangkan ponsel Anda dengan satu perintah",
    "intro": "OpenCode Mobile adalah remote untuk OpenCode di komputer Anda. Sesi Anda terus berjalan di sana; aplikasi menampilkannya dan memungkinkan Anda mengarahkannya.",
    "steps": {
      "get-the-app": {
        "title": "Dapatkan aplikasinya",
        "body": "Instal OpenCode di iPhone Anda dari App Store, atau di ponsel Android Anda dari Google Play."
      },
      "run-this-on-your-computer": {
        "title": "Jalankan ini di komputer Anda",
        "body": "Perintah ini mencetak tautan sekali pakai dan kode QR. Keduanya berfungsi sekali dan kedaluwarsa dalam 5 menit."
      },
      "scan-the-code": {
        "title": "Pindai kodenya",
        "body": "Pindai kode QR dengan aplikasi, atau tempel tautannya. Sesi terbaru komputer Anda terbuka di ponsel."
      }
    },
    "note": "--remote terhubung melalui alamat OpenTunnel, jadi berfungsi dari jaringan apa pun. Di Wi-Fi yang sama, jalankan opencode service set hostname 0.0.0.0 sekali, lalu opencode pair.",
    "facts": [
      "Pemasangan berfungsi dari jaringan apa pun, karena --remote terhubung melalui alamat OpenTunnel.",
      "Tautan dan kode berfungsi sekali dan kedaluwarsa dalam 5 menit.",
      "Biarkan komputer tetap menyala, karena agen berjalan di sana dan bukan di ponsel.",
      "Di Wi-Fi yang sama, jalankan opencode service set hostname 0.0.0.0 sekali, lalu opencode pair."
    ]
  },
  "announcements": {
    "use-your-google-ai-ultra-plan-in-opencode": {
      "text": "Pakai paket Google AI Ultra Anda di OpenCode.",
      "link": "Pelajari lebih lanjut"
    },
    "create-install-and-share-desktop-plugins": {
      "text": "Buat, instal, dan bagikan plugin desktop.",
      "link": "Lihat yang baru di 2.2"
    },
    "desktop-terminals-now-survive-restarts": {
      "text": "Terminal Desktop kini bertahan setelah mulai ulang.",
      "link": "Lihat v2.2.4"
    },
    "agents-can-now-generate-images": {
      "text": "Agen kini dapat membuat gambar.",
      "link": "Lihat v2.2.1"
    },
    "steer-your-sessions-from-your-phone": {
      "text": "Arahkan sesi Anda dari ponsel.",
      "link": "Kenali OpenCode Mobile"
    },
    "a-refreshed-desktop-app": {
      "text": "Aplikasi desktop yang diperbarui.",
      "link": "Lihat yang baru di 2.2"
    }
  }
}
