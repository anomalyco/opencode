import { ProviderIcon } from "@opencode/ui/provider-icon"
import { createMemo, createSignal, For, Show, type JSX } from "solid-js"
import { useI18n } from "../context/i18n"
import { useLanguage } from "../context/language"
import type { BenchmarkId, BenchmarkSeries } from "../lib/benchmarks"
import { filterWeights, formatTtfb, rankLimit, speedRanking, type SpeedMetric, type WeightFilter } from "../lib/ranking"
import type { HomePageData } from "../lib/page-data"
import { providerIconId } from "../lib/provider-icon"
import { benchmarksCard, modelSpeedCard } from "../share/sections"
import { ShareButton } from "../share/share"
import { SectionHeading } from "./section-heading"

type HomeSpeedEntry = HomePageData["speed"][number]

function formatPrice(output?: number) {
  if (output == null || !Number.isFinite(output)) return "–"
  if (output === 0) return "Free"
  if (output >= 10) return `$${output.toFixed(0)}/1M`
  if (output >= 1) return `$${output.toFixed(2)}/1M`
  return `$${output.toFixed(3)}/1M`
}

function WeightToggle(props: { value: WeightFilter; onChange: (value: WeightFilter) => void; label: string }) {
  const options: readonly { id: WeightFilter; label: string; tone?: "open" | "proprietary" }[] = [
    { id: "all", label: "All" },
    { id: "open", label: "Open", tone: "open" },
    { id: "proprietary", label: "Closed", tone: "proprietary" },
  ]
  return (
    <div data-component="usage-filter" data-variant="range" role="group" aria-label={props.label}>
      <For each={options}>
        {(option) => (
          <button
            type="button"
            data-active={props.value === option.id ? "true" : undefined}
            aria-pressed={props.value === option.id}
            onClick={() => props.onChange(option.id)}
          >
            <Show when={option.tone}>
              {(tone) => <i data-slot="rank-swatch" data-tone={tone()} aria-hidden="true" />}
            </Show>
            {option.label}
          </button>
        )}
      </For>
    </div>
  )
}

// Under the table: the weights filter, which is also the bars' legend, and Show all past the top ten.
function RankFooter(props: {
  weight: WeightFilter
  onWeight: (value: WeightFilter) => void
  label: string
  total: number
  expanded: boolean
  onExpand: (value: boolean) => void
}) {
  const i18n = useI18n()
  return (
    <div data-slot="list-footer">
      <WeightToggle value={props.weight} onChange={props.onWeight} label={props.label} />
      <Show when={props.total > rankLimit}>
        <button
          type="button"
          data-slot="show-all"
          aria-expanded={props.expanded}
          onClick={() => props.onExpand(!props.expanded)}
        >
          {props.expanded
            ? i18n.t("home.showTop", { count: rankLimit })
            : i18n.t("home.showAll", { count: props.total })}
        </button>
      </Show>
    </div>
  )
}

export function BenchmarksSection(props: { series: BenchmarkSeries[]; catalogLabs: readonly string[] }) {
  const language = useLanguage()
  const i18n = useI18n()
  const [selectedId, setSelectedId] = createSignal<BenchmarkId>(props.series[0]?.id ?? "swe-bench-pro")
  const [weight, setWeight] = createSignal<WeightFilter>("all")
  const [expanded, setExpanded] = createSignal(false)
  const [activeIndex, setActiveIndex] = createSignal(0)

  const currentSeries = createMemo(() => props.series.find((item) => item.id === selectedId()) ?? props.series[0])

  const ranked = createMemo(() => filterWeights(currentSeries()?.entries ?? [], weight()))
  const rows = createMemo(() => (expanded() ? ranked() : ranked().slice(0, rankLimit)))

  return (
    <section id="benchmarks" data-section="benchmarks">
      <SectionHeading
        href="#benchmarks"
        title="Benchmarks"
        description="Published scores by model."
        share={
          <ShareButton
            label={i18n.t("share.openSection", { title: i18n.t("nav.benchmarks") })}
            card={(locale) => benchmarksCard(locale, props.series, currentSeries()?.id, weight())}
          />
        }
        action={
          <Show when={props.series.length > 0}>
            <label data-component="rank-select">
              <span data-slot="visually-hidden">Benchmark</span>
              <select
                aria-label="Benchmark"
                value={currentSeries()?.id ?? ""}
                onChange={(event) => {
                  setSelectedId(event.currentTarget.value as BenchmarkId)
                  setActiveIndex(0)
                }}
              >
                <For each={props.series}>{(item) => <option value={item.id}>{item.label}</option>}</For>
              </select>
            </label>
          </Show>
        }
      />

      <Show
        when={rows().length > 0}
        fallback={
          <div data-slot="rank-empty">
            <p>No benchmark scores match this filter.</p>
          </div>
        }
      >
        <table
          data-component="rank-chart"
          role="table"
          aria-label={`${currentSeries()?.label ?? "Benchmarks"} rankings`}
        >
          <thead role="rowgroup">
            <tr data-slot="rank-heading" role="row">
              <th data-column="rank" role="columnheader" scope="col">
                Rank
              </th>
              <th data-column="model" role="columnheader" scope="col">
                Model
              </th>
              <th data-column="bar" role="columnheader" scope="col">
                Score (0–100%)
              </th>
              <th data-column="primary" role="columnheader" scope="col">
                Score
              </th>
              <th data-column="secondary" role="columnheader" scope="col">
                Output $/1M
              </th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            <For each={rows()}>
              {(item, index) => (
                <tr
                  data-slot="rank-row"
                  data-active={activeIndex() === index() ? "true" : undefined}
                  role="row"
                  onPointerEnter={() => setActiveIndex(index())}
                >
                  <td data-column="rank" role="cell">
                    {String(index() + 1).padStart(2, "0")}
                  </td>
                  <th data-column="model" role="rowheader" scope="row">
                    <a
                      href={language.route(item.path)}
                      onFocus={() => setActiveIndex(index())}
                      onClick={() => setActiveIndex(index())}
                    >
                      <ProviderIcon id={providerIconId(item.lab)} class="rank-provider-icon" />
                      <span data-slot="rank-model-name">{item.name}</span>
                    </a>
                  </th>
                  <td data-column="bar" role="cell">
                    <div
                      data-component="rank-bar"
                      data-tone={item.openWeights ? "open" : "proprietary"}
                      style={{ "--rank-fill": `${Math.min(100, Math.max(0, item.score))}%` } as JSX.CSSProperties}
                      aria-hidden="true"
                    >
                      <span />
                    </div>
                  </td>
                  <td data-column="primary" role="cell">
                    {item.score.toFixed(1)}%
                  </td>
                  <td data-column="secondary" role="cell">
                    {formatPrice(item.costOutput)}
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
      <RankFooter
        weight={weight()}
        onWeight={(value) => {
          setWeight(value)
          setActiveIndex(0)
        }}
        label="Filter benchmark models by weights"
        total={ranked().length}
        expanded={expanded()}
        onExpand={setExpanded}
      />
    </section>
  )
}

export function ModelSpeedSection(props: { data: HomeSpeedEntry[] }) {
  const language = useLanguage()
  const i18n = useI18n()
  const [metric, setMetric] = createSignal<SpeedMetric>("tps")
  const [weight, setWeight] = createSignal<WeightFilter>("all")
  const [expanded, setExpanded] = createSignal(false)
  const [activeIndex, setActiveIndex] = createSignal(0)

  const ranked = createMemo(() => speedRanking(props.data, metric(), weight()))
  const rows = createMemo(() => (expanded() ? ranked() : ranked().slice(0, rankLimit)))

  const maxValue = createMemo(() => {
    const items = rows()
    if (items.length === 0) return 1
    return metric() === "tps"
      ? Math.max(...items.map((item) => item.tps), 1)
      : Math.max(...items.map((item) => item.ttfbMs), 1)
  })

  return (
    <section id="model-speed" data-section="model-speed">
      <SectionHeading
        href="#model-speed"
        title="Model Speed"
        description="Output speed and latency by model."
        share={
          <ShareButton
            label={i18n.t("share.openSection", { title: i18n.t("nav.modelSpeed") })}
            card={(locale) => modelSpeedCard(locale, props.data, metric(), weight())}
          />
        }
        action={
          <div data-component="usage-filter" data-variant="range" role="group" aria-label="Speed metric">
            <button
              type="button"
              data-active={metric() === "tps" ? "true" : undefined}
              aria-pressed={metric() === "tps"}
              onClick={() => {
                setMetric("tps")
                setActiveIndex(0)
              }}
            >
              TOK/S
            </button>
            <button
              type="button"
              data-active={metric() === "ttft" ? "true" : undefined}
              aria-pressed={metric() === "ttft"}
              onClick={() => {
                setMetric("ttft")
                setActiveIndex(0)
              }}
            >
              TTFT
            </button>
          </div>
        }
      />

      <Show
        when={rows().length > 0}
        fallback={
          <div data-slot="rank-empty">
            <p>No speed data matches this filter.</p>
          </div>
        }
      >
        <table data-component="rank-chart" role="table" aria-label="Model speed rankings">
          <thead role="rowgroup">
            <tr data-slot="rank-heading" role="row">
              <th data-column="rank" role="columnheader" scope="col">
                Rank
              </th>
              <th data-column="model" role="columnheader" scope="col">
                Model
              </th>
              <th data-column="bar" role="columnheader" scope="col">
                {metric() === "tps" ? "Output speed (higher is faster)" : "Time to first token (lower is faster)"}
              </th>
              <th data-column="primary" role="columnheader" scope="col">
                {metric() === "tps" ? "Tok/s" : "TTFT"}
              </th>
              <th data-column="secondary" role="columnheader" scope="col">
                {metric() === "tps" ? "TTFT" : "Tok/s"}
              </th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            <For each={rows()}>
              {(item, index) => {
                const pct = () =>
                  metric() === "tps" ? (item.tps / maxValue()) * 100 : (item.ttfbMs / maxValue()) * 100
                return (
                  <tr
                    data-slot="rank-row"
                    data-active={activeIndex() === index() ? "true" : undefined}
                    role="row"
                    onPointerEnter={() => setActiveIndex(index())}
                  >
                    <td data-column="rank" role="cell">
                      {String(index() + 1).padStart(2, "0")}
                    </td>
                    <th data-column="model" role="rowheader" scope="row">
                      <a
                        href={language.route(item.path)}
                        onFocus={() => setActiveIndex(index())}
                        onClick={() => setActiveIndex(index())}
                      >
                        <ProviderIcon id={providerIconId(item.provider)} class="rank-provider-icon" />
                        <span data-slot="rank-model-name">{item.name}</span>
                      </a>
                    </th>
                    <td data-column="bar" role="cell">
                      <div
                        data-component="rank-bar"
                        data-tone={item.openWeights ? "open" : "proprietary"}
                        style={{ "--rank-fill": `${Math.min(100, Math.max(2, pct()))}%` } as JSX.CSSProperties}
                        aria-hidden="true"
                      >
                        <span />
                      </div>
                    </td>
                    <td data-column="primary" role="cell">
                      {metric() === "tps" ? `${Math.round(item.tps)}/s` : formatTtfb(item.ttfbMs)}
                    </td>
                    <td data-column="secondary" role="cell">
                      {metric() === "tps" ? formatTtfb(item.ttfbMs) : `${Math.round(item.tps)}/s`}
                    </td>
                  </tr>
                )
              }}
            </For>
          </tbody>
        </table>
      </Show>
      <RankFooter
        weight={weight()}
        onWeight={(value) => {
          setWeight(value)
          setActiveIndex(0)
        }}
        label="Filter speed models by weights"
        total={ranked().length}
        expanded={expanded()}
        onExpand={setExpanded}
      />
    </section>
  )
}
