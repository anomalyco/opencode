<p align="center">

  <a href="https://opencode.ai">

    <picture>

      <source srcset=".github/assets/logo-ornate-dark.svg" media="(prefers-color-scheme: dark)">

      <source srcset=".github/assets/logo-ornate-light.svg" media="(prefers-color-scheme: light)">

      <img src=".github/assets/logo-ornate-light.svg" alt="OpenCode ლოგო">

    </picture>

  </a>

</p>

<p align="center">Open Source AI პროგრამირების აგენტი.</p>

<p align="center">

  <a href="https://opencode.ai/discord"><img alt="Discord" src="https://img.shields.io/discord/1391832426048651334?style=flat-square&label=discord" /></a>

  <a href="https://www.npmjs.com/package/@opencode/cli"><img alt="npm" src="https://img.shields.io/npm/v/@opencode/cli?style=flat-square" /></a>

  <a href="https://github.com/anomalyco/opencode/actions/workflows/release.yml"><img alt="Build status" src="https://img.shields.io/github/actions/workflow/status/anomalyco/opencode/release.yml?style=flat-square&branch=dev" /></a>

</p>



<p align="center">

  <a href="README.md">English</a> |

  <a href="README.zh.md">简体中文</a> |

  <a href="README.zht.md">繁體中文</a> |

  <a href="README.ko.md">한국어</a> |

  <a href="README.de.md">Deutsch</a> |

  <a href="README.es.md">Español</a> |

  <a href="README.fr.md">Français</a> |

  <a href="README.it.md">Italiano</a> |

  <a href="README.da.md">Dansk</a> |

  <a href="README.ja.md">日本語</a> |

  <a href="README.pl.md">Polski</a> |

  <a href="README.ru.md">Русский</a> |

  <a href="README.bs.md">Bosanski</a> |

  <a href="README.ar.md">العربية</a> |

  <a href="README.no.md">Norsk</a> |

  <a href="README.br.md">Português (Brasil)</a> |

  <a href="README.th.md">ไทย</a> |

  <a href="README.tr.md">Türkçe</a> |

  <a href="README.uk.md">Українська</a> |

  <a href="README.bn.md">বাংলা</a> |

  <a href="README.gr.md">Ελληνικά</a> |

  <a href="README.vi.md">Tiếng Việt</a> |

  <a href="README.ka.md">ქართული</a> |

</p>



[![OpenCode ტერმინალის ინტერფეისი](services/site/public/v1/docs/assets/lander/screenshot.png)](https://opencode.ai)



---



### ინსტალაცია



```bash

# YOLO

curl -fsSL https://opencode.ai/v2/install | bash



# პაკეტების მენეჯერები

npm i -g @opencode/cli@latest      # ან bun/pnpm/yarn

brew install anomalyco/tap/opencode-v2 # macOS და Linux (რეკომენდებული, ყოველთვის განახლებული)

brew install opencode              # macOS და Linux (ოფიციალური brew ფორმულა, უფრო იშვიათად ახლდება)

sudo pacman -S opencode            # Arch Linux (სტაბილური)

paru -S opencode-beta              # Arch Linux (უახლესი AUR-დან)

mise use -g opencode               # ნებისმიერი ოპერაციული სისტემა

nix run github:anomalyco/opencode  # Nix

```



> [!TIP]

> ინსტალაციამდე წაშალეთ 0.1.x-ზე ძველი ვერსიები.



### დესკტოპ აპლიკაცია (ბეტა)



OpenCode ასევე ხელმისაწვდომია დესკტოპ აპლიკაციის სახით. ჩამოტვირთეთ იგი მისამართიდან: [opencode.ai/download](https://opencode.ai/download).



| პლატფორმა             | ჩამოტვირთვა                        |

| --------------------- | ---------------------------------- |

| macOS (Apple Silicon) | `opencode-desktop-mac-arm64.dmg`   |

| macOS (Intel)         | `opencode-desktop-mac-x64.dmg`     |

| Windows               | `opencode-desktop-win-x64.exe`     |

| Linux                 | `.deb`, `.rpm`, ან `.AppImage`     |



```bash

# macOS (Homebrew)

brew install --cask opencode-desktop

```



#### ინსტალაციის დირექტორია



საინსტალაციო სკრიპტი OpenCode-ს აინსტალირებს `$HOME/.opencode/bin` დირექტორიაში.



### აგენტები



OpenCode მოიცავს ორ ჩაშენებულ აგენტს, რომელთა შორის გადართვაც შეგიძლიათ `Tab` ღილაკით.



- **build** - სტანდარტული, სრული წვდომის მქონე აგენტი დეველოპმენტის სამუშაოებისთვის

- **plan** - მხოლოდ წაკითხვის (read-only) რეჟიმის აგენტი ანალიზისა და კოდის შესწავლისთვის

  - სტანდარტულად კრძალავს ფაილების რედაქტირებას

  - ითხოვს ნებართვას bash ბრძანებების გაშვებამდე

  - იდეალურია უცნობი კოდის ბაზის შესასწავლად ან ცვლილებების დასაგეგმად



ასევე ჩაშენებულია **general** ქვეაგენტი რთული ძიებებისა და მრავალსაფეხურიანი ამოცანებისთვის.

იგი გამოიყენება შიდა პროცესებისთვის და მისი გამოძახება შეგიძლიათ შეტყობინებებში `@general`-ის გამოყენებით.



გაიგეთ მეტი [აგენტების](https://opencode.ai/docs/agents) შესახებ.



### დოკუმენტაცია



OpenCode-ის კონფიგურაციის შესახებ დამატებითი ინფორმაციისთვის [**ეწვიეთ ჩვენს დოკუმენტაციას**](https://opencode.ai/docs).



### წვლილის შეტანა (Contributing)



თუ დაინტერესებული ხართ OpenCode-ის განვითარებაში წვლილის შეტანით, გთხოვთ, pull request-ის გაგზავნამდე გაეცნოთ ჩვენს [წვლილის შეტანის დოკუმენტაციას](./CONTRIBUTING.md).



### OpenCode-ზე დაფუძნებული პროექტები



თუ მუშაობთ პროექტზე, რომელიც დაკავშირებულია OpenCode-თან და სახელწოდებაში იყენებს სიტყვას „opencode“, მაგალითად „opencode-dashboard“ ან „opencode-mobile“, გთხოვთ, დაამატოთ შენიშვნა თქვენს README ფაილში, სადაც განმარტავთ, რომ იგი არ არის შექმნილი OpenCode-ის გუნდის მიერ და არანაირად არ არის დაკავშირებული ჩვენთან.



---



**შემოუერთდით ჩვენს საზოგადოებას** [Discord](https://discord.gg/opencode) | [X.com](https://x.com/opencode)
