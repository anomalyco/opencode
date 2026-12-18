<p align="center">
  <a href="https://opencode.ai">
    <picture>
      <source srcset=".github/assets/logo-ornate-dark.svg" media="(prefers-color-scheme: dark)">
      <source srcset=".github/assets/logo-ornate-light.svg" media="(prefers-color-scheme: light)">
      <img src=".github/assets/logo-ornate-light.svg" alt="לוגו OpenCode">
    </picture>
  </a>
</p>
<p align="center">סוכן קידוד AI בקוד פתוח.</p>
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
  <a href="README.he.md">עברית</a>
</p>

[![OpenCode Terminal UI](services/site/public/v1/docs/assets/lander/screenshot.png)](https://opencode.ai)

---

### התקנה

```bash
# YOLO
curl -fsSL https://opencode.ai/v2/install | bash

# מנהלי חבילות
npm i -g @opencode/cli@latest          # או bun/pnpm/yarn
brew install anomalyco/tap/opencode-v2 # macOS ו-Linux (מומלץ, תמיד עדכני)
brew install opencode                  # macOS ו-Linux (החבילה הרשמית של brew, מתעדכנת פחות)
sudo pacman -S opencode                # Arch Linux (יציב)
paru -S opencode-beta                  # Arch Linux (גרסה אחרונה מ-AUR)
mise use -g opencode                   # כל מערכת הפעלה
nix run github:anomalyco/opencode      # Nix
```

> [!TIP]
> הסירו גרסאות ישנות מ-0.1.x לפני ההתקנה.

### אפליקציית שולחן עבודה (BETA)

OpenCode זמין גם כאפליקציית שולחן עבודה (Desktop). ניתן להוריד אותה מ-[opencode.ai/download](https://opencode.ai/download).

| פלטפורמה              | הורדה                            |
| --------------------- | -------------------------------- |
| macOS (Apple Silicon) | `opencode-desktop-mac-arm64.dmg` |
| macOS (Intel)         | `opencode-desktop-mac-x64.dmg`   |
| Windows               | `opencode-desktop-win-x64.exe`   |
| Linux                 | `.deb`, `.rpm`, או `.AppImage`   |

```bash
# macOS (Homebrew)
brew install --cask opencode-desktop
```

כדי לבנות את OpenCode (Rune) מקוד המקור או לנסות גרסאות `dev` לשולחן העבודה, עיינו ב-[`packages/desktop`](./packages/desktop).

#### תיקיית ההתקנה

סקריפט ההתקנה מתקין את OpenCode בתיקייה `$HOME/.opencode/bin`.

### סוכנים (Agents)

OpenCode כולל שני סוכנים מובנים שניתן לעבור ביניהם באמצעות מקש `Tab`.

- **build** - סוכן ברירת המחדל, עם גישה מלאה לעבודת פיתוח
- **plan** - סוכן לקריאה בלבד לניתוח וחקירת קוד
  - חוסם עריכת קבצים כברירת מחדל
  - מבקש אישור לפני הרצת פקודות bash
  - אידיאלי להכרת בסיסי קוד לא מוכרים או לתכנון שינויים

בנוסף קיים תת-סוכן בשם **general** לחיפושים מורכבים ולמשימות רב-שלביות.
הוא משמש באופן פנימי וניתן להפעיל אותו באמצעות `@general` בהודעות.

קראו עוד על [סוכנים](https://opencode.ai/docs/agents).

### תיעוד

למידע נוסף על אופן ההגדרה של OpenCode, [**עברו לתיעוד שלנו**](https://opencode.ai/docs).

### תרומה לפרויקט

אם אתם מעוניינים לתרום ל-OpenCode, אנא קראו את [מדריך התרומה](./CONTRIBUTING.md) לפני פתיחת pull request.

### בנייה על בסיס OpenCode

אם אתם עובדים על פרויקט הקשור ל-OpenCode ומשתמשים ב-"opencode" כחלק משמו, לדוגמה "opencode-dashboard" או "opencode-mobile", אנא הוסיפו הערה ב-README שלכם המבהירה שהפרויקט אינו נבנה על ידי צוות OpenCode ואינו קשור אלינו בשום צורה.

---

**הצטרפו לקהילה שלנו** [Discord](https://discord.gg/opencode) | [X.com](https://x.com/opencode)
