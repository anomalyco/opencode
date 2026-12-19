<p align="center">
  <a href="https://opencode.ai">
    <picture>
      <source srcset=".github/assets/logo-ornate-dark.svg" media="(prefers-color-scheme: dark)">
      <source srcset=".github/assets/logo-ornate-light.svg" media="(prefers-color-scheme: light)">
      <img src=".github/assets/logo-ornate-light.svg" alt="لوگوی OpenCode">
    </picture>
  </a>
</p>
<p align="center">ایجنت کدنویسی هوش مصنوعی متن‌باز.</p>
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
  <a href="README.fa.md">فارسی</a> |
  <a href="README.ar.md">العربية</a> |
  <a href="README.no.md">Norsk</a> |
  <a href="README.br.md">Português (Brasil)</a> |
  <a href="README.th.md">ไทย</a> |
  <a href="README.tr.md">Türkçe</a> |
  <a href="README.uk.md">Українська</a> |
  <a href="README.bn.md">বাংলা</a> |
  <a href="README.gr.md">Ελληνικά</a> |
  <a href="README.vi.md">Tiếng Việt</a>
</p>

[![OpenCode Terminal UI](services/site/public/v1/docs/assets/lander/screenshot.png)](https://opencode.ai)

---

### نصب

```bash
# YOLO
curl -fsSL https://opencode.ai/v2/install | bash

# مدیران بسته
npm i -g @opencode/cli@latest      # یا bun/pnpm/yarn
brew install anomalyco/tap/opencode-v2 # macOS و Linux (توصیه‌شده، همیشه به‌روز)
brew install opencode              # macOS و Linux (فرمول رسمی brew، کمتر به‌روز می‌شود)
sudo pacman -S opencode            # Arch Linux (پایدار)
paru -S opencode-beta              # Arch Linux (آخرین نسخه از AUR)
mise use -g opencode               # هر سیستم‌عاملی
nix run github:anomalyco/opencode  # Nix
```

> [!TIP]
> پیش از نصب، نسخه‌های قدیمی‌تر از 0.1.x را حذف کنید.

### اپلیکیشن دسکتاپ (BETA)

OpenCode همچنین به‌صورت یک اپلیکیشن دسکتاپ در دسترس است. آن را از [opencode.ai/download](https://opencode.ai/download) دانلود کنید.

| پلتفرم               | دانلود                             |
| --------------------- | ---------------------------------- |
| macOS (Apple Silicon) | `opencode-desktop-mac-arm64.dmg`   |
| macOS (Intel)         | `opencode-desktop-mac-x64.dmg`     |
| Windows               | `opencode-desktop-win-x64.exe`     |
| Linux                 | `.deb`، `.rpm` یا `.AppImage`      |

```bash
# macOS (Homebrew)
brew install --cask opencode-desktop
```

#### پوشه نصب

اسکریپت نصب، OpenCode را در `$HOME/.opencode/bin` نصب می‌کند.

### Agents

OpenCode دو ایجنت داخلی دارد که می‌توانید با کلید `Tab` بین آن‌ها جابه‌جا شوید.

- **build** - ایجنت پیش‌فرض با دسترسی کامل برای کارهای توسعه
- **plan** - ایجنت فقط‌خواندنی برای تحلیل و کاوش کد
  - به‌طور پیش‌فرض ویرایش فایل را رد می‌کند
  - پیش از اجرای فرمان‌های bash اجازه می‌گیرد
  - ایده‌آل برای کاوش در کدبیس‌های ناآشنا یا برنامه‌ریزی تغییرات

همچنین یک ساب‌ایجنت **general** برای جست‌وجوهای پیچیده و کارهای چندمرحله‌ای در نظر گرفته شده است.
این ایجنت به‌صورت داخلی استفاده می‌شود و می‌توان آن را با نوشتن `@general` در پیام‌ها فراخوانی کرد.

درباره [agents](https://opencode.ai/docs/agents) بیشتر بدانید.

### مستندات

برای اطلاعات بیشتر درباره نحوه پیکربندی OpenCode، [**به مستندات ما مراجعه کنید**](https://opencode.ai/docs).

### مشارکت

اگر به مشارکت در OpenCode علاقه‌مند هستید، لطفاً پیش از ارسال pull request، [مستندات مشارکت](./CONTRIBUTING.md) ما را بخوانید.

### ساخت روی OpenCode

اگر روی پروژه‌ای کار می‌کنید که به OpenCode مرتبط است و از «opencode» به‌عنوان بخشی از نام خود استفاده می‌کند، برای نمونه «opencode-dashboard» یا «opencode-mobile»، لطفاً یادداشتی در README خود اضافه کنید تا روشن شود که این پروژه توسط تیم OpenCode ساخته نشده و به هیچ شکلی وابسته به ما نیست.

---

**به جامعه ما بپیوندید** [Discord](https://discord.gg/opencode) | [X.com](https://x.com/opencode)
