# Мультирут для панелей Files и Review на референс-путях конфига

План реализации: панели **Files** (`features/files`) и **Review** (`features/review`) десктопа
работают с несколькими корнями — основным каталогом проекта плюс локальными референс-путями
из карты `references` конфига сервера. Дерево Files и блоки диффов Review группируются по
рутам; каждая секция сворачивается; сверху панели — кнопки «свернуть всё» / «развернуть всё».

## 1. Скоуп

**Входит:**
- Руты панелей = `project.directory` (главный, всегда первый) + локальные референсы из `reference.list`.
- Files: лес деревьев (секция на рут), сворачивание секций, collapse-all / expand-all сверху.
- Review: блоки диффов, сгруппированные по рутам, сворачиваемые секции, те же кнопки.
- Обновление каталога референсов по серверному событию `reference.updated`.
- Обе сборки: нативный десктоп и `wasm32`-веб (features компилируются на оба таргета).

**Не входит (решение от 2026-12-18):**
- Git-референсы (`{ type: "git", repository, branch }`) — это серверные клоны в глобальном кэше
  (`Repository.cachePath`), не папки проекта; фильтруются на клиенте (`source.type == "local"`).
- Референсы с `hidden: true` — фильтруются (как в автокомплите TUI).
- Files-панель в TUI (её там нет) и prompt-комплит референсов (уже существует).

## 2. Архитектурный контекст (проверенный evidence)

### 2.1 Референс-пути: сервер уже готов end-to-end

| Звено | Точка кода |
| --- | --- |
| Схема конфига: `references` = `Record<имя, string \| {path} \| {repository, branch, description?, hidden?}>` | `packages/schema/src/config/reference.ts:6-23` (`Config.Reference`) |
| Нормализация legacy `reference` → `references` | `packages/core/src/config/normalize.ts:102-115` |
| Плагин резолвит записи: локальные пути относительно каталога конфиг-файла (`~` → home), git — как есть; публикация через `ctx.reference.transform` | `packages/core/src/config/plugin/reference.ts:15-52` (`localPath`:64, `validAlias`:54, `local`:58) |
| `Reference.Service`: `list()` возвращает `Info[]`, git-рефы материализуются клоном в `Repository.cachePath`, поллинг-рефреш, событие `reference.updated` | `packages/core/src/reference.ts:44-141` (`list`:51, поллинг:97-107, publish:118-124) |
| Схема ответа: `Info { name, path (абсолютный!), source, description?, hidden? }`; `Event.Updated` (`reference.updated`, ephemeral) | `packages/schema/src/reference.ts` |
| HTTP: `GET /api/reference` → `{ location, data: Info[] }` | `packages/server/src/handlers/reference.ts:6-8` |
| Референсы **пер-локация**: хендлер выполняется внутри инстанса локации запроса — каждая директория резолвит референсы своего конфига | `packages/server/src/location.ts:73-110` (`requestRef`: парсит `location[directory]` / заголовок `x-opencode-directory` / fallback cwd) |

### 2.2 Как панели получают данные сегодня (один рут)

**Files** (`features/files` → хост-адаптер `apps/desktop/src/surfaces/files/mod.rs`):
- Рут: `FilesHost::session_project_root` (`features/files/src/host.rs:157`) → `project.directory`
  (адаптер: `apps/desktop/src/surfaces/files/mod.rs:151`); для драфта — `draft_directory` (`host.rs:166`).
- Листинг: `fetch_live_dir` (`features/files/src/data.rs:572`) → `opencode_kit::servers::fs::list_entries`
  (`crates/opencode-kit/src/servers/fs.rs`, `GET /api/fs/list?location[directory]=…`).
- Поиск: `fetch_live_find` (`data.rs:588`, `/api/fs/find`), чтение: `/api/fs/read/…` (`data.rs:515`).
- Жизненный цикл загрузки корня: `TreeLoad` (`features/files/src/tree_machine.rs:22`, бэкофф 1/2/4 с,
  `ROOT_RETRY_MAX_AUTO = 3`); троттл-рефреш: `TreeRefresh` + `TREE_REFRESH_THROTTLE = 500 ms`
  (`tree_machine.rs:16`); батчи: `spawn_root_load` / `step_and_spawn_refresh`
  (`features/files/src/ops.rs:143,160`) — листят корень `""` + раскрытые каталоги одним батчем.
- Состояние на сессию: `WorkspaceState` (`features/files/src/lib.rs`) — `dir_binding` (:75,
  `DirBinding`/`DirKey` — индекс путей), `expanded_dirs` (:78), `tree_load` (:125), `tree_refresh`
  (:127), `tree_load_gen`/`tree_refresh_gen`, `tree_rev`; дерево строится `build_workspace_tree`
  (`lib.rs:505`, из `known_files`/`known_dirs`/`expanded_dirs`).
- Вью: `viewer.rs:201` (`pub fn view`), фильтр/`ui.fileTree` — `features/files/src/view.rs`,
  отфильтрованный вид — `view/filtered.rs`.
- Watch — **per-open-file**, мультирута не касается: `POST /api/experimental/fs/watch?location[directory]=<dir>`
  с `{path}` / `unwatch` (`features/files/src/watch.rs:662`).

**Review** (`features/review` → адаптер `apps/desktop/src/surfaces/review/mod.rs`):
- Рут: `ReviewHost::session_project_root` (`surfaces/review/mod.rs:34`) — самый длинный ворктри
  `project.directory`, содержащий каталог сессии; иначе `project.directory`; иначе каталог сессии
  (паритет с легаси `folder-machine.ts`).
- Метаданные: `prefetch_vcs` (`features/review/src/engine/reads.rs:16`, `GET /api/vcs`), кэш
  `vcs_cache` по ключу `(server_base, dir_key)` (`features/review/src/lib.rs:192`, `dir_key`:183).
- Диффы: `GET /api/vcs/diff?location[directory]=…&mode={git|branch}&context=N[&base=…][&untracked=folders]`
  (фсампл: `features/review/src/folders.rs:187`; хендлер: `packages/server/src/handlers/vcs.ts:89-102`).
  Фетчи — `opencode_code_view::data::review` (`fetch_live_diff_only`, `fetch_live_vcs`,
  `ReviewFetchSpec`/`ReviewFetchScope`), состояние — `ReviewPane` (`lib.rs:290`: `sessions:
  HashMap<String, SessionReview>`, `diff_mode`, `expand_mode`, `asked`, `vcs_fetch: AsyncLatest`).
- Инвалидация по событию: `note_branch_updated` (`engine/reads.rs:36`); десктопный реактор событий —
  `apps/desktop/src/session/events/react.rs:544` (плечо `vcs.branch.updated`; паттерн для
  `reference.updated`).

### 2.3 Готовая логика референсов в TUI (что переиспользуем по контракту)

| Что | Где | Берём |
| --- | --- | --- |
| `GET /api/reference` per-location → `Info[]` | `packages/tui/src/mini/catalog.shared.ts:98`; Rust: `packages/cli-rs/crates/store/src/driver/requests.rs:1073` | контракт вызова |
| Рефеш по `reference.updated` из стрима | `packages/tui/src/mini/stream-v2.transport.ts:396` | паттерн подписки |
| Фильтр `hidden` | `packages/cli-rs/crates/tui/src/prompt/autocomplete/mod.rs:612` | фильтр |
| `Map<имя → путь>` — всё, что нужно панелям | обе TUI | модель данных |

Код TUI дословно не переносится (TS/Solid и store-driver — не `opencode-kit`); парсинг
`@alias/путь:10-20` (`packages/tui/src/prompt/reference-completion.ts`) панелям не нужен.

## 3. Дизайн решения

### 3.1 Модель рутов

```
RootList (per (server_base, location.directory)):
  [0] главный рут  = project.directory / draft dir   — всегда первый, секция не скрывается из списка
  [1..n] локальные референсы = reference.list → filter(source.type == "local" && hidden != true)
```

- Каталог референсов запрашивается в локации **главного рута** (`location[directory]=<project.directory>`).
- Ключ каталога — `(server_base, dir_key(location))` — тот же принцип, что у `vcs_cache` review.
- Порядок стабильный: главный, затем референсы в порядке ответа сервера по возрастанию имени.

### 3.2 UI

- **Files**: лес секций. Заголовок секции = имя референса (для главного — имя проекта; аналог
  текущего заголовка), сабтитул — `basename(path)`/тильда-путь, шеврон сворачивания. Секции
  повторяют поведение директорий дерева (chevron, счётчик файлов). Верхняя панель дерева — две
  иконки: collapse-all / expand-all (влияют на все секции рутов; сворачивание секции = скрыть
  её содержимое, не трогая `expanded_dirs` внутри).
- **Review**: те же две кнопки над списком диффов; блоки диффов группируются секциями по рутам
  с теми же заголовками. Рут без изменений — секция со счётчиком «0» (не исчезает, чтобы кнопки
  были предсказуемы). Руты без git (`Load::NoVcs`) и с ошибкой — секция с состоянием ошибки
  (переиспользуем `Load::Failed/NoVcs` из `features/review/src/session/mod.rs:44-73`).
- Состояния ошибки референса (папка удалена/недоступна): секция Files показывает состояние
  `TreeLoad::Failed` с ретраем (переиспользуем машину `tree_machine.rs` на секцию).
- Свернутость секций — состояние сессии в панели (не персистится в v1; см. §6).

### 3.3 Потоки данных

```
react.rs (событие "reference.updated")
  → инвалидирует каталог в обеих панелях → refetch reference.list → перестроить секции
     (свернутость секций и раскрытость каталогов сохраняются по имени рута)

Files:  для каждого рута — свой spawn_root_load/refresh-батч (листинг не смешивается);
        find (/api/fs/find) выполняется per-рут и мержится с тегом рута
Review: prefetch_vcs + diff-фетч per-рут (N запросов /api/vcs/diff);
        сводка additions/deletions в шапке панели = сумма по рутам
```

## 4. Этапы реализации

### Этап 0 — ветка и базлайн

- Ветка `multiroot-references` (правила имён: ≤3 слов, дефисы, без префиксов).
- Базлайн: `scripts/guardrails.sh` в `packages/desktop` зелёный до изменений.
- Ручной прогон: `scripts/dev-fast.sh`, панель Files и Review на живой сессии — зафиксировать
  текущее поведение одним рутом (скриншоты для PR).

### Этап 1 — `opencode-kit`: фетч каталога референсов

**Файл:** `crates/opencode-kit/src/references.rs` (новый; реэкспорт из `src/lib.rs`).

- `pub async fn list(server: &Server, directory: &str) -> Result<Vec<ReferenceInfo>, WireError>` —
  `GET /api/reference?location[directory]=<directory>` (энкод пути: `opencode_search::query::encode_fs_path`
  / `percent_encode` — как в `features/files/src/data.rs:572`; распаковка конверта `{location, data}` —
  по образцу `crates/opencode-kit/src/servers/fs.rs::list_entries`).
- Типы: `ReferenceInfo { name: String, path: String, source: ReferenceSource, hidden: Option<bool> }`,
  `ReferenceSource::{Local { .. }, Git { .. }}` (serde-tagged `type` — зеркально
  `packages/schema/src/reference.ts`).
- Хелпер `pub fn local_roots(infos: &[ReferenceInfo]) -> Vec<(String, String)>` — фильтр
  `source.type == "local"` и `hidden != true`, сортировка по имени; возвращается `(имя, abs_path)`.
- `#![forbid(unsafe_code)]` (стандарт crate'а), без тестов (политика воркспейса), файл ≤800 строк.
- Проверка: `cargo check -p opencode-kit`, `pwsh scripts/web.ps1 -Check` (модуль должен собираться
  на `wasm32` — HTTP идёт через `ureq-web`/`Server`, как у `fs.rs`).

### Этап 2 — Files: лес деревьев по рутам

**Ядро рефакторинга:** `WorkspaceState` (`features/files/src/lib.rs`) сегодня однорутовый.
Выделяем per-рут состояние:

- Новый `RootState` (там же, `lib.rs`): переносит `known_files`, `known_dirs`, `dir_binding`,
  `expanded_dirs`, `tree_load`, `tree_refresh`, `tree_load_gen`, `tree_refresh_gen`, `tree_rev`.
- `WorkspaceState` получает: `roots: Vec<RootState>` (индекс 0 — главный), `collapsed_roots:
  BTreeSet<String>` (ключ — имя рута; главный тоже сворачиваем), `references: ReferenceCatalog`.
- `ReferenceCatalog` (новый small-модуль `features/files/src/references.rs`): `state`
  (idle/loading/ready/failed — явная машина по правилам «Explicit state machines» из AGENTS.md),
  `entries: Vec<(String, String)>` после `local_roots`, `rev: u64`; фетч через `AsyncLatest`
  (`opencode_kit::async_task`) — образец: `vcs_fetch` в `features/review/src/lib.rs:290`.
- Точки данных:
  - `build_workspace_tree` (`lib.rs:505`, `data.rs`) — строит дерево per-рут;
    `spawn_root_load`/`step_and_spawn_refresh` (`ops.rs:143,160`) — принимают рут и диспатчат
    батчи с его `directory`; `fetch_live_dir`/`fetch_live_find` (`data.rs:572,588`) — сигнатура
    уже принимает `directory`, меняется вызов на путь рута.
  - `FindFetch` (`data.rs:58`) — per-рут фетчи поиска; мерж результатов с тегом рута в
    `filtered_files_view` (`view/filtered.rs`).
- Вью (`viewer.rs:201`, `view.rs`, `view/filtered.rs`):
  - Секция рута: заголовочная строка (имя + шеврон + счётчик) + дерево рута; свернутая секция
    рендерит только заголовок. Анимация раскрытия — по инвариантам «Motion & disclosure»
    (`.h(0.0)` collapse-обертки на `col()`, `.clip_soft`, см. AGENTS.md), как у существующих
    disclosures; `keep_on_screen` — только по правилам sticky-заголовков.
  - Верхняя панель: кнопки collapse-all / expand-all (`collapsed_roots` ← все имена / ← пусто);
    иконки из существующего набора, тултипы через `t!`.
- Хост-трейт: новых методов минимум — каталог берёт `live_server()` + главный рут из
  `session_project_root`/`draft_directory` (уже есть, `host.rs:157,166`); при необходимости
  добавить `fn server_label`-подобный доступ не требуется.
- Память (раздел «Memory & performance» AGENTS.md): каталог — bounded (референсов единицы,
  `shrink_to`-гистерезис не нужен при таком размере), `estimated_bytes()` для `RootState`
  переносится, в `shell/perf/breakdown/` ничего нового (тот же класс данных).
- Фикстуры/сторис: `fixture_root()` путь — сторя Files должна показывать лес: добавить
  фикстурный каталог с двумя рутами (сторя без ассерций, по правилам «No tests»).

### Этап 3 — Review: секции диффов по рутам

- Каталог референсов: тот же контракт, свой экземпляр в `ReviewPane` (`lib.rs:290`) —
  `references: ReferenceCatalog` (структуру можно вынести в общий small-crate при росте;
  v1 — дублируем ~60 строк, кросс-фичевые зависимости запрещены, Lane C-крейт ради двух
  полей не заводим; решение пересмотреть при этапe 4, если логика разрастётся).
- `SessionReview` (`features/review/src/session/mod.rs`) получает группировку:
  - `roots: Vec<RootChanges>` — `RootChanges { name: String, dir_key: String, load: Load,
    files: Vec<FileDiff> }`; индекс 0 — главный рут (текущий путь `session_project_root`
    адаптера `surfaces/review/mod.rs:34` без изменений).
  - Фетч: цикл по рутам в `engine/reads.rs` — `prefetch_vcs` (:16) и diff-фетчи per-рут через
    `ReviewFetchSpec` (`opencode_code_view::data::review`); `asked`/`revision` в `ReviewPane`
    расширяются ключом рута (образец: `asked: Option<(String, ChangeMode, u64, ReviewFetchScope)>`).
  - Сводка в шапке: сумма `additions/deletions` по рутам (`meta_lines`, `lib.rs:275`).
  - `note_branch_updated` (:36) — инвалидация по `(server_base, dir_key)` уже пер-рут.
- Вью (`chrome.rs` — общий хром панели, `session/` — рендер):
  - Секции по рутам с заголовком (имя рута + счётчик + `+x −y`), шеврон, `collapsed_roots` в
    `ReviewPane`; кнопки collapse-all / expand-all рядом с существующим переключателем режима.
  - Пустой рут («0 changes») — свернутая заглушка-секция; `Load::NoVcs`/`Failed` — секция с
    сообщением (`session/mod.rs:44-73`).
- `folders.rs:187` (`untracked=folders`) — вызовы получают директорию рута.

### Этап 4 — событие `reference.updated`

- `apps/desktop/src/session/events/react.rs` — новое плечо `"reference.updated"` рядом с
  `vcs.branch.updated` (:544): инвалидирует `ReferenceCatalog` в FILES/REVIEW-слотах и
  запускает refetch; паттерн доставки в фичу — как `review::note_branch_updated`
  (`features/review/src/engine/reads.rs:36`).
- Инвалидация сохраняет: `collapsed_roots` (по имени), `expanded_dirs` (по совпадению пути),
  порядок рутов пересобирается (главный первым).
- Карточка локации (`apps/desktop/src/shell/view/location_card.rs:224` — образец кэш-рефеша по
  событию) — не трогаем, но сверяем, что новое событие не ломает её стемпы.

### Этап 5 — i18n, сторис, проверки

- Строки: `crates/opencode-i18n/locales/rune/en.json` — новые ключи (тултипы кнопок, заголовки
  секций, «no changes», ошибки рута), затем `ru.json`; `scripts/tables-check.sh` ловит расхождение
  ключей — прогнать до коммита.
- Сторис: сторя Files с фикстурой двух рутов (+ один несуществующий путь для состояния ошибки);
  сторя Review с диффами двух рутов. Регистрация в `apps/desktop/src/stories/order.rs`
  (проверяется `tables-check.sh`).
- Верификация (по чек-листу «Working here»):
  - `scripts/guardrails.sh` (arch-check: ≤94 поля `App` не затрагивается — всё в `StateSlots`;
    ≤800 строк на файл; CommonJS плагинов не касается).
  - `scripts/clippy.sh` (`-D warnings`).
  - `pwsh scripts/web.ps1 -Check` (wasm32-сборка обеих фич).
  - `cargo check -p session-view --examples` — если трогали re-export'ы (не должны).
  - Ручная матрица: живая сессия с `references` в конфиге (2 локальные папки + git-реф + hidden-реф
    — первые два показываются, последние два нет); свернуть/развернуть каждую секцию и всё сразу;
    правка файла в референс-папке → рефреш дерева и review; удаление папки → секция Failed;
    `reference.updated` (правка конфига) → секции перестроились без потери свернутости; веб-сборка
    (`dev:live`-аналог браузера) — тот же прогон.

## 5. Риски и ограничения

- **Рефакторинг `WorkspaceState`** (Этап 2) — самый широкий: трогает индекс, фильтр, вью.
  Держать `DirKey`/`DirBinding` семантику (кэш-ключи `matches_live`) на рут.
- **Референсы пер-локация**: каталог берётся в локации главного рута; если конфиг референса
  лежит в самом референс-каталоге — его референсы не рекурсивно подтягиваются (так и задумано).
- **Мультирут-диффы** — N запросов `/api/vcs/diff`; при большом числе референсов держать
  параллельность через существующий `AsyncLatest` (один активный батч, как сегодня).
- **`fs.watch`** — per-file, изменений не требует (каждый вотч несёт `location[directory]`
  своего рута, `features/files/src/watch.rs:662`).
- **Персистентность свернутости** — сознательно не в v1 (кандидат в следующий шаг через
  `read_json`/`write_json` хоста, `host.rs:248,253`).

## 6. Курсор разработки

> Обновлять этот раздел при каждом заходе: статус этапов и «где мы сейчас».

| Этап | Статус | Примечание |
| --- | --- | --- |
| 0. Ветка + базлайн | ✅ готово | ветка `multiroot-references`; `guardrails.sh` 14/14 (baseline) |
| 1. kit `references.rs` | ✅ готово | `list()` + `local_roots()` + `LocalRoot::label()` + `format/parse` + `ReferenceCatalog` (dirty-invalidate); `cargo check` rc=0 |
| 2. Review фундамент | ✅ готово | `ReviewPane.refs` (каталог + refs_key/refs_asked/refs_fetch), `prefetch_references`/`apply_fetched_refs`/`note_references_updated` (engine/reads.rs), prefetch в `ensure_session_with_scope`, drain в poll; vtable + App-метод + плечо `"reference.updated"` в react.rs |
| 3. Review срез 1 — данные | ✅ готово | `DiffFetch { fetched, refs }`, `RefState` + `SessionReview.ref_states`; `review_refs` (вложенные в более ранний рут исключаются, Turn — без рефов), `fetch_with_refs` (main + per-ref `fetch_live_summary_only`, best-effort), `merge_ref_summary` (`format_reference_path` префикс, перестройка `build_change_tree`+`insert_folder_nodes`); `apply_fetched_refs` бампает `revision`+`Immediate` (перезапуск ensure с рефами); URI-проверка: tab-id `//`+`document_path` — плоские строки, `@alias/rel` round-trip ок |
| 3б. Review срез 1 — UI | 🚧 кнопки готовы | `plugins/review/panel.js`: `rootAliases(doc)` + кнопки Collapse/Expand all roots в хедере сайдбара (`ui.button`, `doc.Tree().Collapse/Expand(alias)`); i18n `ui.sessionReviewV2.collapseRoots/expandRoots` в `official/en.json`+`ru.json`; merged-дерево приходит через существующий контракт |
| 3в. Строки ошибок/пустых рефов | ⬜ не начат | нужен доступ к `SessionReview.ref_states` из JS: расширить `DiffService` в `opencode-plugin-spec` (метод `RefStates(sid)`: `[{alias, state, count?, why?}]` → `contract.json` + кодоген), реализовать в `apps/desktop/src/plugin_host/native/diff.rs` (рядом с `files`/`summary`, данные — `session_review(app, sid).ref_states`), строки под корнями в `panel.js` (+ i18n en/ru) |
| 3г. Корень главного рута в Review | ✅ готово | Аса-поправка усвоена: в Git|Branch **всегда** префикс `@<rootDisplay>/` (main включён; Turn — bare); main display = `basename(session_directory)` не уступает рефам, рефы уникализируются цепочкой basename→alias→alias-N (kit `main_display`/`display_names(reserved)`); префикс в одном месте `fetch_live_review` (code-view `spec.prefix`: meta+files old/new+folders до дерева/payloads); inverse `strip_main_prefix`/`with_main_prefix`/`review_read_target` в `features/review`; границы: `spawn_file_text_fetch` (review_read_target), `folders.rs` untracked URL, `mobile::open_file`, `native/diff::files_impl` (бейджи Files), `open_in::button` (main strip, реф — скрыт), `focus_change`/`defer_focus` (bare→prefixed); кнопки корней — segmented expand→collapse (иконки `review-expand-lines`/`review-collapse-lines`); сортировка корней: main-first всегда + иконка `sliders` с меню «Осн. первым»/«По имени» (`TreeModel.SetRootSort` → `SessionReview.root_sort`, стор `panel.rootSort/rootsMode`); имена корней без `@` (rename `node.name` в `build_change_tree`), строки корней цветом `p.text` (`tree_row_in` `strong`) |
| 4. Review срез 2 (Full hydration) | ✅ готово | мерж рефов перенесён в code-view `fetch_live_review` (`ReviewFetchSpec.refs: Vec<RefTarget>` + `FetchedDiffs.refs: RefFetchState`; реф читается тем же запросом/скоупом, `prefix_change_list`+`merge_change_list` до дерева и Full-payload → инлайн-диффы и текст файлов рефов; пустые рефы не льются в дерево, main-корень в дереве всегда (`insert_folder_nodes` + `name_roots`); сортировка main-first в `apply_fetched_diffs`) |
| 4а. Аннотации строк для рефов/префиксов | ✅ готово | `Notes::mapped` (features/annotations) каноникализирует view-путь во все методы; канон ключа: main `@main/rel`→bare `rel` (совместимо со старыми комментариями и Files), реф `@display/rel`→`@configAlias/rel`; `review_notes`/`review_doc_path` в apps (каталог+main_root) на границах `open_comment_source`/`showing_review`/`scroll_to_lines`/`view_selection`/`set_view_selection`/`line_preview`/`other_file`; ui_view строит Notes через `review_notes`; M-метки: review-панель получает полный `kinds` (`cur.kinds`) — `letter()` рисует mix→M; отправка file-comment в промпт: `send.rs` строит file-контекст через `annotation_read_target` (реф-ключ → каталог рефа из каталога), иначе путь `@alias/rel` не существует и сервер ретёрнит сообщение |
| 4б. Режимы изменений | ✅ проверено, новых не добавляем | Решение пользователя: только уже существующие в опенкоде варианты main-рута, без новых. Существующие (`Git`=working staged+unstaged+untracked, `Branch`=vs дефолтная ветка, `Turn`=последний ход, main-only) уже применяются к рефам автоматически — `spec.mode` уходит в каждый ref-запрос. Живая проверка API: `consul` working=1 (только `.codegraph/`), branch=2; `qa_python` working=5, branch=5. staged/unstaged/committed не добавляем (протокол не трогаем, bun для регена не нужен) |
| 5. Files: лес рутов | ⬜ не начат | неймспейс `@alias/rel` (§3.4 Q1), резолвер в трёх точках, per-рут `SessionFiles`, секции в `plugins/file/panel.js` |
| 6. i18n + сторис + проверки | ⬜ не начат | en→ru, стори двух рутов, guardrails |

**Текущий курсор (2026-12-18, заход 3):** срез 1 по данным готов (компилируется, guardrails
зелёные, закоммичено+запушено в форк, CI диспатчнут): per-ref summary-фетчи мержатся в дерево
изменений с префиксом `@alias/` — панель Review получает синтетические корневые папки через
существующий контракт. Осталось по срезу 1: JS-часть — кнопки collapse/expand-all по корням
и строки ошибок/пустых рефов в `plugins/review/panel.js` + i18n. Затем срез 2 и Files.

### 3.4 Решение Асы (2026-12-18, architecture-decision) — канон

- **Q1, неймспейс Files**: канонический путь референс-файла — `@<алиас>/<отн>`, главный рут —
  голые относительные пути. Один `format(alias, rel)`/`parse(path)` живёт в kit рядом с
  `LocalRoot`; маппинг на абсолютные пути — резолвер во `features/files` (каталог — Q3);
  резолюция только в трёх точках: `open_in_path` (host.rs:293), URL-фетиши (data.rs), watch
  (watch.rs). Сервер fs-эндпоинты про `@` не знают — и не должны. Коллизии: `@x/…` при
  известном алиасе `x` — референс-неймспейс; неизвестный алиас или без `/` — главный рут;
  алиас-тень на литеральную папку `@x` главного рута принята и документируется; референс,
  вложенный в проектный рут, даёт два doc-ключа на один файл — НЕ дедуплицировать.
  Отвергнуты: типизированный root-identity (всё строковое), `ref://`/абсолютные пути (утечка
  окружения в persist), серверная резолюция `@` (расширение публичного API).
- **Q2, Review**: конечное состояние 3б подтверждено — один аккордеон `SessionReview`,
  `FileDiff.path` префиксуется тем же `format()` перед `build_change_tree` (рефакторинга не
  нужно: дерево строится из path-строк, data/review.rs:283-298). Срезы ПЕРЕСИНТЫ: срез 1 =
  каталог + per-ref фетчи + мерж-дерево сразу на `SummaryOnly` (бывший 3а-рендер отброшен как
  throwaway); срез 2 = `Full` hydration. Turn-режим вне мультирута (`ReviewCacheKey::Turn` без
  directory). Per-ref сабстейт `alias → Loading|Ready|NoVcs|Failed` внутри `SessionReview`;
  failed-реф не блокирует главный. Бюджеты гидрации — общие на сессию, без per-root капов.
  Вложенный реф (путь внутри более раннего рута) в Review исключается (главный первый, затем
  порядок конфига) — в Files НЕ исключается; асимметрия намеренная.
- **Q3, каталог**: общий `ReferenceCatalog` в kit (Lane C): стейт-машина
  `Idle/Loading/Ready{roots,rev}/Failed` per `(server_base, directory)`, инвалидируется по
  `reference.updated`, фильтры применяются ровно один раз. Дедупликация алиасов НЕ нужна —
  сервер хранит sources в `Map` (reference.ts:113), имена уже уникальны (последний в порядке
  конфига побеждает). Паттерн `vcs_fetch`/`vcs_asked` остаётся per-feature (обёртка фичевых
  данных). Инстанс каталога держит каждая фича у себя.
- **Проверенные открытые вопросы** (закрыты root'ом, подтверждены Асой): fs-эндпоинты
  адресуют любую директорию через `location[directory]` (watch уже шлёт `WatchPath::Outside`,
  watch.rs:640-656) — серверных изменений нет; алиасы уникальны by construction; `reference.updated`
  доходит до десктопного `react(StreamEvent)` (react.rs:210) — плечо-строка в match; 
  `build_change_tree` принимает мерж префиксованных путей без рефакторинга.
- **Инварианты реализации** (финал после поглощения дельты): `@`-спецкод только в format/parse
  kit; главные пути без префикса; резолюция в трёх точках через единственный резолвер; на
  `reference.updated` — ревалидация открытых doc-ключей **и recent-записей** (алиас исчез →
  unbind/закрыть; перенацеливание алиаса на другой рут покрывается той же ревалидацией —
  last-wins Map делает alias→path живым); один `format()` перед `build_change_tree`; ключи
  каталога = `(server_base, directory)` как у `DirKey`/`vcs_cache`; каталог хранит только
  метаданные рутов; плечо `reference.updated` в react.rs инвалидирует **все живые инстансы
  каталога** обеих фич (rev-bump + refetch), не один глобальный; watch референс-рутов едет на
  существующей форме `WatchPath::Outside{dir, name}` с `dir=<абс. путь референса>` — новых
  вариантов watch и серверной поверхности не нужно; дедупликации алиасов в kit нет (зеркало
  серверного списка; «последний в порядке конфига побеждает»); `@` энкодится только на
  file://-границе URI, никогда внутри канонического пути.
- **Риски**: тухлые `@алиас` doc-ключи после правки конфига (лечится ревалидацией — обязана
  быть реализована); `@` в file:// URI при строгом RFC 8089-парсере (проверить URI-хелпер kit,
  энкодить только на границе URI); литеральная папка `@foo` в тени алиаса (документируется);
  голодание рутов при общем бюджете гидрации (per-root капы — follow-up при факте); итоги
  Review меняются из-за исключения вложенных рефов (документировать в UI).

**Открытие A (Files, 2026-12-18):** однорутовость Files — в семантике путей, не только в
состоянии. `read_directory` (`features/files/src/data.rs:423`) всегда резолвит файл в
`host.session_directory(sid)`; пути дерева, tab-id (`file://<path>`), `open_in_path(rel)`,
watch-таргеты и `recent` — относительные к ОДНОМУ корню. Референс-файлы требуют неймспейса
`@<имя>/…` (конвенция уже есть в TUI-автокомплите: `packages/tui/src/prompt/reference-completion.ts`)
+ маппинга в `read_directory`/`watch::target`/`open_in_path`. Плюс per-рут листинг:
`SessionFiles` (`lib.rs:71`, не «WorkspaceState») разрезается на главный рут + `refs:
Vec<RefTree>`; батчи уже маршрутизируются по `DirKey` (`path_index.rs:49`, `shared_dirs` —
каталог уже пер-директория), `DirBatch` (`lib.rs:530`) получает тег рута.

**Открытие B (Review, 2026-12-18):** полный инлайн-диффы-мерж (`@имя/путь` в один аккордеон)
упирается в hydration-слой `opencode_code_view::data::review` (`PreparedReview`,
`DiffDocState`, `SharedSlice`-бюджеты, `session/mod.rs:111` `SessionReview`). Отсюда срезы:
- **3а** — каталог референсов (fetch через `opencode_kit::references`, паттерн `prefetch_vcs`
  из `engine/reads.rs:16`), секции по рутам ниже основного аккордеона со summary-строками
  (`read_json_bytes_summary_only`, `opencode_code_view/src/data/review.rs:171`), шевроны и
  collapse/expand-all у заголовка. Клик по файлу референса — без действия (Files ещё однорутовый).
- **3б** — инлайн-диффы референсов: префикс `@имя/` в `FileDiff.path` перед `build_change_tree`
  (синтетические корневые папки бесплатно дают сворачиваемость и уникальные ключи docs);
  `open_file_in_files_panel` для `@…` путей — no-op до Этапа 2. Turn-режим вне скоупа мультирута.

**Открытые микрорешения (решать по ходу, не блокируют):**
- Иконки collapse/expand-all — взять существующие из набора `opencode-ui::widgets`/иконок Rune.
- Сигнатура `RootChanges.load` — переиспользовать `Load` из `session/mod.rs` как есть или
  завернуть в `enum` с no-git/ошибкой на уровне секции.
- Нужен ли отдельный `references.rs`-модуль внутри каждой фичи или общий helper в kit
  (`ReferenceCatalog` как переиспользуемая структура в `opencode-kit`, Lane C) — принять на
  Этапе 2, если дублирование начинает превышать ~100 строк.
- (новое) Параллельность N фетчей референсов: последовательно через один `AsyncLatest` или
  fan-out с общим капом — решить на срезе 3а по профилю задержек.

## 7. История изменений

- **2026-12-18 (заход 1)** — v1 плана. Зафиксирован скоуп: локальные референсы only, hidden — фильтр,
  git-рефы исключены; главный рут всегда первый. Архитектурный evidence собран CodeGraph'ом
  (сервер: schema → plugin → `Reference.Service` → `GET /api/reference`; панели: точки данных
  Files/Review; TUI: контракт `reference.list` + `reference.updated`). Решения пользователя:
  Files — лес сворачиваемых рутов; Review — сворачиваемые блоки диффов по рутам; кнопки
  collapse/expand-all сверху в обеих панелях.
- **2026-12-18 (заход 1, итог)** — Этапы 0–1 выполнены: ветка, зелёный базлайн guardrails,
  `crates/opencode-kit/src/references.rs` (фетч `GET /api/reference`, фильтр `local_roots`,
  wasm-совместимо; `cargo check` и структура по образцу `servers/fs.rs`). Два открытия уточнили
  срезы: Files требует неймспейс путей `@имя/…` (Открытие A), Review разбит на 3а/3б из-за
  глубины hydration-слоя (Открытие B). Порядок этапов изменён: следующий — срез 3а Review,
  Files после него (был раньше — оказался тяжелее Review).
- **2026-12-18 (решение Асы)** — `mode=architecture-decision`, три вопроса решены: Q1 неймспейс
  `@<алиас>/<отн>` с format/parse в kit и резолюцией в трёх точках features/files; Q2 один
  мерж-аккордеон с префиксом через тот же `format()` перед `build_change_tree`, срезы
  пересинты (срез 1 = SummaryOnly-мерж вместо throwaway-секций бывшего 3а); Q3 общий
  `ReferenceCatalog` в kit. Открытые вопросы Асы закрыты верификацией root'а (fs-эндпоинты
  location-addressed; алиасы уникальны Map'ом; `reference.updated` — плечо в react.rs:210;
  `build_change_tree` принимает префиксы без рефакторинга). Портативный пакет:
  `~/.local/share/lean-ctx/packages/1fe662c12ecb2658/20261218.ctx.json`.
