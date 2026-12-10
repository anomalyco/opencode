# OpenCode Rust Fork Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Рабочий терминальный агент на основе OpenCode с Rust TUI, профилями API и подтверждённой совместимостью Xingchi.

**Architecture:** Расширить существующий Rust CLI/TUI upstream; оставить агентный цикл и provider/auth pipeline на TypeScript. Клиент и сервер закреплены одной версией. Совместимость нынешнего адаптера Xingchi — обязательный gate, а не предположение.

**Tech Stack:** OpenCode v2.5.1 / `d98c6c183c72d0f9aa66108721b2a27c04936df2`; Bun 1.4.4, TypeScript, Effect 4.1.0; Rust edition 2024, закреплённый upstream toolchain, OpenTUI 0.9.15. Новые библиотеки сейчас не выбираются.

**Spec:** [Короткий дизайн](2026-12-10-opencode-rust-fork-design.md), исходное задание `OPENCODE-RUST-PROMPT.md` в рабочем проекте.

## Global Constraints

- Статус: план для утверждения. Реализация, сборки и тесты в этом проходе запрещены.
- Рабочая копия upstream: `<local-checkout>`; все последующие пути исходников относительны ей.
- Не менять установленный OpenCode, исходные конфиги, ключи и историю; не копировать секреты в репозиторий.
- Реальные запросы к моделям — только после отдельного разрешения пользователя на конкретный сценарий; публикация GitHub такого разрешения не даёт.
- Chat Completions и Responses — отдельные режимы. Без tools не заявлять полноценное редактирование кода.
- Сохранить LICENSE и вложенные уведомления; не менять generated clients вручную.
- Не использовать `dev:live` против установленного сервера: для этого проекта необходима изолированная среда.

## Review Focus

1. Старый `@ai-sdk/openai` и native v2 provider могут строить разные запросы: gate replay до заявления совместимости.
2. Одинаковый base URL у нескольких профилей не должен смешивать секреты/аккаунты.
3. Перезапуск или отмена посреди tools не должен повторять shell/правку без явного состояния.
4. Сервер и клиент с разными версиями не должны незаметно подключаться друг к другу.
5. Неизвестные capabilities/usage/тарифы нельзя заменять оптимистичными значениями.

## 1. Подтверждённая основа

Релиз: [v2.5.1](https://github.com/anomalyco/opencode/releases/tag/v2.5.1), опубликован 2026-12-09T20:39:51Z. `git ls-remote --symref` показал default `dev`; checkout тега дал указанный полный SHA. Последний релиз проверен GitHub API, а не только поисковой выдачей.

Ссылки на исходники ниже фиксируются этим [деревом commit](https://github.com/anomalyco/opencode/tree/d98c6c183c72d0f9aa66108721b2a27c04936df2). Номера строк относятся только к нему.

| Узел | Путь, символ/строки | Что подтверждено |
|---|---|---|
| Лицензия/стек | `LICENSE:1–12`; `package.json:5,8,79` | MIT, copyright 2025 opencode; Bun/TS/Effect |
| Rust TUI | `packages/cli-rs/README.md:3–4`; `Cargo.toml:5–9,47` | Уже существующий Rust/OpenTUI HTTP-клиент; README предупреждает о незавершённой поставке, паритет не гарантирован |
| Генерация клиента | `packages/cli-rs/docs/architecture.md:50–70` | ClientApi → generated Rust API/types; `/api/event`, connected/reconnect |
| Клиент/transport | `crates/api/src/client.rs:53,71,88,94`; `transport.rs:64–82` внутри cli-rs | `Client`, `new`, `auth`, `header`, подменяемый `Transport` |
| Сессии | `packages/cli-rs/crates/api/src/generated/methods.rs:34–47` | `session_create/get/switch_model/prompt/shell/fork` |
| Расширение provider/auth | `packages/plugin/src/promise/provider.ts:15–31`; `integration.ts:10–42` | ProviderEditor/ProviderDomain.transform, add/update; OAuth/key/command/env |
| Миграция адаптера | `packages/core/src/aisdk-native.ts:85,130,209` | `@ai-sdk/openai` переписывается в `@opencode/ai/providers/openai` |
| Выбор протокола | `packages/ai/src/provider.ts:30,76`; `packages/ai/src/providers/openai.ts:79` | Первый language API — default; у native OpenAI Responses раньше Chat, неизвестная модель может получить этот default |
| Старые конфиги | `packages/core/src/v1/config/migrate.ts:135,140,184,196` | settings api, headers, packageSpecifier, migrateModel; наличие мигратора не доказывает сетевой паритет |
| Изоляция Rust | `packages/cli-rs/crates/local/src/paths.rs:10,34–45`; `channel.rs:7,25–30` | APP=opencode, XDG data/cache/state; config override не меняет остальное; shared service/channel |
| Изоляция TS | `packages/util/src/global.ts:12,79` | app=opencode; отдельный config override |
| Выбор backend | `packages/cli-rs/README.md:20–21`; `crates/service/src/connect.rs:161`; `docs/architecture.md:75–91` | TS_BIN → соседний binary → PATH; explicit server/standalone/shared service; риск замены общего сервера |
| Permissions/diff | `packages/protocol/src/groups/permission.ts:27–29`; `packages/cli-rs/crates/tui/src/routes/session/permission.rs`, `prompt/submit.rs`, `plugins/diffs/viewer.rs` | Уже есть API разрешений, отправка ввода и diff UI; расширять их, не писать второй цикл |

Дополнительные точки фактического pipeline:

| Область | Путь и символы |
|---|---|
| Загрузка provider | `packages/core/src/provider.ts:214,221,254,259,266`: `builtinPackages`, `loadPackage`, `nativeSettings`, `modelSettings`, timeout |
| Обнаружение config | `packages/core/src/config/discovery.ts:13,29`: имена конфигов, systemDirectory; `config/plugin/provider.ts:18,91,214,245`: Plugin, baseURL и model package |
| Настройки модели | `packages/schema/src/config/provider.ts:22,80,94,110`: Overlays settings/headers/body, ModelConfig, capabilities и limits |
| Auth и refresh | `packages/core/src/credential.ts:18–33`: OAuth/Key/External/expiring; `credential/sql.ts:5`: CredentialTable; `plugin/provider/openai.ts:66,119`: authorize/refresh; `plugin/provider/chatgpt.ts:107`: signIn |
| HTTP и ошибки | `packages/ai/src/route/executor.ts:115,150`: RequestExecutor, requestTarget/httpFailure |
| Chat stream/tools | `packages/ai/src/protocols/openai-chat.ts:39,850,1192,1264`: route, stream, ToolStream.appendOrStart/finishAll |
| Responses stream/tools | `packages/ai/src/protocols/open-responses.ts:35,792,1225,1301`: route, stream, appendExisting/finish; `openai-responses.ts:26`: PATH |
| Агентный цикл/сохранение | `packages/core/src/session/runner/llm.ts:274,325`: runStep, tool definitions/durable settlement; `session.ts:135,284`: Interface/Service |
| Разрешения | `packages/core/src/permission.ts:43,49`: AssertInput/invocation; сохранить существующие policy/saved/sql |

Официальная текущая документация [providers](https://opencode.ai/docs/providers/) и [CLI providers](https://opencode.ai/docs/cli/providers/) сверена, но при расхождении источником истины остаётся выбранный commit.

## 2. Совместимость

| Режим | Подтверждено | Не подтверждено / gate |
|---|---|---|
| Xingchi, исходная установка | Пользователь подтвердил API; локально `@ai-sdk/openai`, `https://api.xingchiapi.com/v1`, `gpt-6.1-sol`; дополнительные профили имеют `x-openai-actor-authorization` | Версия binary, точный маршрут/протокол, роль заголовка, streaming/tool calling и причина зависимости от OpenCode; реальный запуск не выполнялся |
| Xingchi на v2.5.1 | Есть миграция старых настроек | Native rewrite меняет реализацию адаптера. Запретить декларацию совместимости до replay и разрешённого живого сценария |
| Chat Completions | Upstream имеет отдельный native Chat API | Совместимость каждого произвольного endpoint, tools и моделей проверяется отдельно |
| Responses | Upstream имеет отдельный native Responses API | Не подменять им Chat; соответствие конкретному прокси неизвестно |

Безопасная локальная проверка: binary найден в `~/.opencode/bin/opencode`; config найден в стандартном каталоге. Версия `@opencode-ai/plugin` 1.19.6 в package metadata не считается версией binary. Ключи и значения заголовков не включены в документы. Импортировать весь конфиг со всеми провайдерами не требуется.

## 3. Модули и предлагаемые интерфейсы

Новые пути и API в этом разделе — проектные решения, ещё не существующий код.

| Файл | Ответственность / интерфейс |
|---|---|
| `packages/cli-rs/crates/local/src/profiles.rs` (новый) | `Profile`, `Protocol`, `SecretRef`, `ModelCapabilities`; `load_profiles(path) -> Result<Vec<Profile>>`, `save_profiles(path, profiles) -> Result<()>`; versioned JSON, atomic write |
| `packages/cli-rs/crates/tui/src/profiles.rs` (новый) | Состояние мастера/списка профилей; `ProfileWizard`, `ProfileAction`; UI не резолвит и не логирует секреты |
| `packages/core/src/config/profiles.ts` (новый) | `compileProfile(profile: Profile) -> ProviderConfig`, `resolveSecret(ref: SecretRef) -> Effect<Redacted>`; только сервер читает env/file/upstream auth |
| `packages/core/src/config/profile-url.ts` (новый) | `normalizeBaseUrl(input: string, protocol: Protocol) -> Result<string>`; сохранять proxy prefix, отклонять full method URL с пояснением |
| `packages/schema/src/profile.ts` (новый) | Общая schema профиля, protocol enum, capabilities; исключить секретные значения из публичного DTO |
| `packages/protocol/src/groups/profile.ts` (новый) | HTTP API list/upsert/activate и явно запрошенной диагностики; upstream schema patterns; генерируемые Rust DTO |
| `packages/server/src/profile.ts` (новый, подключить к существующей композиции) | Обработчики API, сохранение/компиляция в отдельный provider ID; ни одного запроса к модели при upsert |
| `packages/cli-rs/crates/local/src/paths.rs`, `channel.rs`; `packages/util/src/global.ts`; `crates/service/src/connect.rs` | Namespace/channel/bundled backend/private process, отсутствие fallback к исходной установке |
| Существующие Rust `prompt/submit.rs`, `permission.rs`, `plugins/diffs/viewer.rs` | Использовать штатные session/model/permission API; UI переключения, статусов, collapsible tools, diff |
| `docs/compatibility/xingchi.md` (новый) | Только обезличенные результаты и различия протокола; без токенов, исходного полного конфига и приватных путей |

Профиль: `id/name`, `protocol`, `baseUrl`, `adapterId/integrationId`, `auth` (bearer/header/none/upstream + SecretRef), header refs, `models[]` с точным ID, tools/images/context и nullable ценой. `SecretRef` — env/file/upstream credential reference, не plaintext. Значения заголовков, которые являются credentials, тоже SecretRef. Для custom profile использовать явные native `/openai/chat` или `/openai/responses`, подтвердив точный specifier в этапе 1; `upstream` сохраняет выбранную integration.

## 4. Этапы реализации после утверждения

### Этап 1 — совместимость и изоляция (блокирует остальные)

- [ ] Установить фактическую версию рабочего binary без обновления установки; закрепить соответствующие исходники и adapter dependency. Снять только явно разрешённый обезличенный HTTP/SSE fixture на локальном recorder, не отправляя запрос провайдеру.
- [ ] Добавить `docs/compatibility/xingchi.md` с route, auth scheme, обязательными headers, body fields, streaming/tools и refresh поведением: каждое поле пометить observed/unknown.
- [ ] Сравнить legacy и v2 запросы offline. Если эквивалентность не достигнута — остановить migration Xingchi, предложить закрепление рабочего upstream или минимальный порт исходного адаптера. Не реализовывать незаметную замену.
- [ ] Изменить namespace/channel в обеих частях, запретить discovery исходного service/PATH, закрепить bundled server и standalone; проверить locks/temp/env, credentials и SQLite. Исключить автоматическое чтение исходных project/system конфигов; импорт только явный. Не импортировать историю автоматически.
- [ ] Добавить Rust local tests `fork_paths_are_isolated`, `backend_never_falls_back_to_path`, service test `foreign_server_is_not_restarted`; фикстуры оригинальных конфигов сравнивать побайтно до/после, не читать живые секреты в тестах.
- [ ] Проверка: `bun run --cwd packages/cli-rs cargo test -p opencode-local fork_paths`; затем соответствующие crate filters для backend/service. Результат: исходный service и файлы не затронуты, fork использует только свои каталоги. Имена новых test filters задаются этим планом.

### Этап 2 — схема профилей и server API (после 1)

- [ ] Реализовать схему/compileProfile/resolveSecret/normalizeBaseUrl и provider IDs, server storage с правами владельца. Импорт только после preview выбранного профиля; inline secrets переносить в отдельное credential storage, в JSON оставлять ссылку.
- [ ] Добавить `packages/core/test/config/profiles.test.ts` и `profile-url.test.ts`: два профиля одного endpoint имеют разные credentials; bearer/header/none; `/proxy/v1` не теряется; нет двойного `/v1`; full `/chat/completions` и `/responses` дают пояснение; unknown params диагностируются; secrets отсутствуют в DTO/log/errors.
- [ ] Отдельно проверить отсутствие `/models`: ручной ID сохраняется и используется; discovery вызывается только по явной команде, 404 не блокирует настройку.
- [ ] Узкая проверка из `packages/core`: `bun run test test/config/profiles.test.ts test/config/profile-url.test.ts`; затем существующие `bun run test test/config/provider.test.ts test/provider.test.ts`. Использовать wrapper `packages/core/script/test.ts:22`, создающий временные HOME/XDG/config и очищающий credentials; не запускать тесты из корня.
- [ ] Добавить profile HttpApi; `bun run generate` из `packages/client`, затем `bun run generate` и `bun run check:drift` из `packages/cli-rs`. Generated файлы не редактировать. Результат: безопасный CRUD профилей, никаких модельных запросов при сохранении.

### Этап 3 — offline protocol gate (после 2)

- [ ] Добавить `packages/core/test/provider/profile-transport.test.ts`, локальный mock HTTP/SSE без внешней сети. Тестировать отдельно Chat и Responses; запросы special API сравнивать с разрешённым обезличенным fixture, а не выдуманной копией.
- [ ] Проверки: события SSE и UTF-8 по одному байту/с границей внутри символа; tool arguments по нескольким пакетам, несколько индексов, незавершённый JSON/EOF; отмена и timeout; 401/403/429/5xx; unsupported params; prefix URL; no `/models`; отсутствие секретов в диагностике. Частичный tool call не исполняется.
- [ ] Узкая команда из `packages/core`: `bun run test test/provider/profile-transport.test.ts`. После неё из `packages/ai`: `bun test test/provider/openai-chat.test.ts test/provider/openai-responses.test.ts` и `bun test test/tool-stream.test.ts test/stream-diagnostics.test.ts test/http-hooks.test.ts`. Использовать cassette replay по умолчанию, без ключей и без `RECORD=true`. Результат: явный protocol routing и предсказуемые ошибки, ни одного платного запроса.

### Этап 4 — Rust UX и продолжение сессий (после 2–3)

- [ ] Добавить мастер/список профилей; показать активные профиль/модель/status/context. Смена модели вызывает штатный `session_switch_model` только между ходами; несовместимая history/tools даёт понятный отказ или документированную серверную нормализацию.
- [ ] Использовать существующие tools/permission/diff компоненты. Не исполнять инструменты из Rust повторно. При cancel дождаться серверного статуса; после reconnect сверять сессию, не отправлять prompt заново автоматически.
- [ ] Добавить модули в `packages/cli-rs/crates/tui/tests/all/` и зарегистрировать в `main.rs` (не создавать отдельные integration binaries): `profile_wizard`, `profile_switch`, `profile_resume`. Проверить клавиатуру, неизвестные usage/capabilities, terminal restore после штатного выхода/ошибки/сигнала, ограниченные очереди, сворачивание tools и diff.
- [ ] Команды: `bun run --cwd packages/cli-rs cargo test -p opencode-tui profile_`; затем `bun run --cwd packages/cli-rs cargo check -p opencode-api`; `bun run --cwd packages/cli-rs cargo fmt --check`. В `packages/core` проверить `bun run test test/session-model-request.test.ts test/session-model-request-hooks.test.ts` и `bun run test test/session-runner-tool-events.test.ts test/session-permission-decline.test.ts`. Ожидается PASS, без обращения к установленному OpenCode.

### Этап 5 — вертикальный сценарий и поставка (после 1–4)

- [ ] Собрать: `bun run --cwd packages/cli-rs cargo build --release --bin opencode-native`. Package cargo script устанавливает закреплённую native библиотеку OpenTUI; делать это только в фазе реализации, сейчас не запускалось.
- [ ] На mock backend и временном проекте: запуск → профиль → потоковый ответ → read файла/tool call → permission → diff/подтверждение → изменение → сохранение → выход → перезапуск/продолжение. Отдельно interrupt посреди tools: нет повторной команды.
- [ ] Запустить требуемые upstream checks из cli-rs: `bun run cargo clippy --locked --workspace --all-targets -- -D warnings`, `bun run cargo test --locked --workspace --no-fail-fast`, `bun run check:drift`; при готовом изолированном TS binary — `OPENCODE_RS_REQUIRE_TS=1 bun run cargo test --locked --workspace --no-fail-fast`, `bun run parity:machines`. PATH/TS_BIN указывает исключительно на fork backend. TS typecheck затронутых пакетов — их `bun run typecheck`.
- [ ] Получить отдельное разрешение на реальный Xingchi запрос с названным профилем/моделью и сценарием; выполнить тот же сценарий через сохранённый исходный механизм. Только после успешного запуска пометить live verified. При отказе/недоступности честно оставить compatibility pending.
- [ ] Перед релизом: MIT/third-party notices, отдельное имя binary и README с поддерживаемыми протоколами, ограничениями, установкой/удалением, отсутствие auto-update к upstream backend; собрать проверяемые release artifacts. Публичный форк без этих проверок не объявлять готовым продуктом.

## 5. Обновления и границы

Upstream remote сохраняется отдельно; рабочая ветка основана на выбранном release SHA. Обновлять осознанным merge нового release в отдельной ветке; проверить migration, protocol generation, isolation и fixtures до переключения поставляемой пары. Не тащить исходные аккаунты/историю массовой миграцией. Если Rust TUI не имеет нужного паритета — довести конкретные элементы или оставить релиз preview, не скрывать потерю функций.

Первая версия не включает массовый перенос backend на Rust, автоматическую параллельную генерацию, модели по ролям и новый UX ветвлений. Тарифы показывать только при подтверждённых данных. Ограничения сервиса Xingchi/условия авторизации в этом исследовании не установлены; не делать выводов о допустимости заменяющего клиента по одному успешному mock.

## 6. Что сделано сейчас

Исследованы исходники и безопасные поля локальных настроек, закреплён checkout, подготовлены дизайн/план, по явному разрешению создан публичный GitHub fork. Приложение не изменено. Тесты, сборки, установка зависимостей и реальные API-запросы не запускались. Утверждение относится к архитектуре и этапам выше; live API проверка требует отдельного разрешения позднее.
