import { ProviderIcon } from "@opencode/ui/provider-icon"
import { createMemo, createSignal, For, Show, type JSX } from "solid-js"
import { useLanguage } from "../context/language"
import type { BenchmarkId, BenchmarkSeries } from "../lib/benchmarks"
import type { HomePageData } from "../lib/page-data"
import { providerIconId } from "../lib/provider-icon"
import { SectionHeading } from "./section-heading"

type WeightFilter = "all" | "open" | "proprietary"
type SpeedMetric = "tps" | "ttft"

type HomeSpeedEntry = HomePageData["speed"][number]

const ROW_LIMIT = 15

function formatPrice(output?: number) {
  if (output == null || !Number.isFinite(output)) return "–"
  if (output === 0) return "Free"
  if (output >= 10) return `$${output.toFixed(0)}/1M`
  if (output >= 1) return `$${output.toFixed(2)}/1M`
  return `$${output.toFixed(3)}/1M`
}

function formatTtfb(ms: number) {
  if (ms < 1000) return `${Math.round(ms)}ms`
  return `${(ms / 1000).toFixed(2)}s`
}

function WeightToggle(props: { value: WeightFilter; onChange: (value: WeightFilter) => void; label: string }) {
  const options: readonly { id: WeightFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "open", label: "Open Weights" },
    { id: "proprietary", label: "Proprietary" },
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
            {option.label}
          </button>
        )}
      </For>
    </div>
  )
}

export function BenchmarksSection(props: { series: BenchmarkSeries[]; catalogLabs: readonly string[] }) {
  const language = useLanguage()
  const [selectedId, setSelectedId] = createSignal<BenchmarkId>(props.series[0]?.id ?? "swe-bench-pro")
  const [weight, setWeight] = createSignal<WeightFilter>("all")
  const [activeIndex, setActiveIndex] = createSignal(0)

  const currentSeries = createMemo(
    () => props.series.find((item) => item.id === selectedId()) ?? props.series[0],
  )

  const rows = createMemo(() => {
    const entries = currentSeries()?.entries ?? []
    const filtered =
      weight() === "open"
        ? entries.filter((item) => item.openWeights)
        : weight() === "proprietary"
          ? entries.filter((item) => !item.openWeights)
          : entries
    return filtered.slice(0, ROW_LIMIT)
  })

  return (
    <section id="benchmarks" data-section="benchmarks">
      <SectionHeading
        href="#benchmarks"
        title="Coding Benchmarks"
        description="Official coding benchmark scores from models.dev."
        action={
          <div data-slot="rank-controls">
            <Show when={props.series.length > 1}>
              <div data-component="usage-filter" data-variant="range" role="group" aria-label="Benchmark">
                <For each={props.series}>
                  {(item) => (
                    <button
                      type="button"
                      data-active={currentSeries()?.id === item.id ? "true" : undefined}
                      aria-pressed={currentSeries()?.id === item.id}
                      onClick={() => {
                        setSelectedId(item.id)
                        setActiveIndex(0)
                      }}
                    >
                      {item.label}
                    </button>
                  )}
                </For>
              </div>
            </Show>
            <WeightToggle
              value={weight()}
              onChange={(value) => {
                setWeight(value)
                setActiveIndex(0)
              }}
              label="Filter benchmark models by weights"
            />
          </div>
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
        <div data-slot="rank-legend" aria-hidden="true">
          <span>
            <i data-tone="open" />
            Open weights
          </span>
          <span>
            <i data-tone="proprietary" />
            Proprietary
          </span>
        </div>
        <table data-component="rank-chart" role="table" aria-label={`${currentSeries()?.label ?? "Coding Benchmarks"} rankings`}>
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
                      <Show when={item.openWeights}>
                        <span data-slot="rank-badge">OPEN</span>
                      </Show>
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
    </section>
  )
}

export function ModelSpeedSection(props: { data: HomeSpeedEntry[] }) {
  const language = useLanguage()
  const [metric, setMetric] = createSignal<SpeedMetric>("tps")
  const [weight, setWeight] = createSignal<WeightFilter>("all")
  const [activeIndex, setActiveIndex] = createSignal(0)

  const rows = createMemo(() => {
    const filtered =
      weight() === "open"
        ? props.data.filter((item) => item.openWeights)
        : weight() === "proprietary"
          ? props.data.filter((item) => !item.openWeights)
          : props.data
    const sorted =
      metric() === "tps"
        ? filtered.toSorted((a, b) => b.tps - a.tps || a.ttfbMs - b.ttfbMs)
        : filtered.toSorted((a, b) => a.ttfbMs - b.ttfbMs || b.tps - a.tps)
    return sorted.slice(0, ROW_LIMIT)
  })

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
        description="Real-world output throughput and time to first token across OpenCode (past 7 days)."
        action={
          <div data-slot="rank-controls">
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
                Tokens/sec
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
            <WeightToggle
              value={weight()}
              onChange={(value) => {
                setWeight(value)
                setActiveIndex(0)
              }}
              label="Filter speed models by weights"
            />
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
        <div data-slot="rank-legend" aria-hidden="true">
          <span>
            <i data-tone="open" />
            Open weights
          </span>
          <span>
            <i data-tone="proprietary" />
            Proprietary
          </span>
        </div>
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
                  metric() === "tps"
                    ? (item.tps / maxValue()) * 100
                    : (item.ttfbMs / maxValue()) * 100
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
                        <Show when={item.openWeights}>
                          <span data-slot="rank-badge">OPEN</span>
                        </Show>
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
    </section>
  )
}
