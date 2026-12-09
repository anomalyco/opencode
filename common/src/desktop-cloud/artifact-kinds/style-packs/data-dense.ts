import { buildStylePack } from './build'

export const DATA_DENSE = buildStylePack({
  id: 'data-dense',
  name: 'Data-dense',
  version: 1,
  description: 'Neutral greys, bordered panels, compact tabular type, mono for ids, colour spent only on status, data series and one primary action.',
  guidelines: `Data-dense dashboards. Neutral greys carry the UI. Colour is spent only on status (the success, warning, danger and info tokens), data series (primary first, then accent, then the status colours) and one primary action per region. Never tint headers, sidebars or cards with brand colour.
Type: Inter with tabular numerals; JetBrains Mono (the mono style) for ids, hashes, timestamps, logs and price ladders. Body 13px, tables 12-13px, labels 11-12px muted, panel titles (h3) 13px semibold, page title (h1) 20px. KPI values 24-28px.
Density: 4px grid. Rows 28px (24 dense, 20 for logs and order books). Buttons are sm (32px); the Input main is 44px, so keep fields to filter bars and forms and use sm buttons or text chips in panel headers. Panel padding 12, gaps 8-12.
Structure: a 48px top bar + a 220-240px sidebar + content (+ an optional 300px detail rail). Content is a grid of bordered panels (1px border, radius 6, no shadow) on a slightly darker canvas. Terminal layouts may butt panels together at radius 0.
Every panel has a 36px header: title left, controls right (time range, granularity, expand, more).
Tables: a muted caption-style header, hairline row dividers, numbers right-aligned, text truncated with maxLines 1, an id column first in mono.
KPI row: label, big tabular number, a signed delta pill with an arrow, an optional sparkline.
Charts: draw them with shapes: horizontal 1px gridlines only, the series as a path shape (stroke series colour, strokeWidth 2) over a closed path filled with chart-area (the series at 10-16% alpha), 11px muted ticks, dot legends, dashed reference lines (strokePattern) for averages and targets. Series 1 (the primary) for single-series charts. Up = green and down = red only when the data means up or down.
Status: a 6-8px dot plus a label for state; small radius-4 pills on surface-alt with status-coloured text for severity; coloured text for HTTP codes.
Icons: 14-16px line icons, muted. No illustrations, emoji or photos.
The dark theme (near-black canvas, one-step-lighter panels) is the default for trading and ops tools.
Show keyboard hints (⌘K, /) on search and primary actions.
Avoid: shadows on panels, gradients except chart area fills, radii above 8, text above 14px outside titles and KPIs, centred numbers, wrapped cells, more than one filled button per region.`,
  tokens: {
    colors: {
      background: '#f7f7f8',
      surface: '#ffffff',
      'surface-alt': '#f2f2f4',
      text: '#18181b',
      muted: '#63636e',
      border: '#e4e4e8',
      primary: '#2f6feb',
      'on-primary': '#ffffff',
      accent: '#0ea5a4',
      'chart-area': '#2f6feb24',
      success: '#16a34a',
      danger: '#dc2626',
      warning: '#b45309',
      info: '#0369a1',
    },
    themes: {
      dark: {
        background: '#0a0b0d',
        surface: '#121417',
        'surface-alt': '#1a1d21',
        text: '#e8e9eb',
        muted: '#8b9099',
        border: '#23272d',
        primary: '#4c8dff',
        'on-primary': '#0a0b0d',
        accent: '#2dd4bf',
        'chart-area': '#4c8dff2e',
        success: '#22c55e',
        danger: '#f04452',
        warning: '#f5a524',
        info: '#38bdf8',
      },
    },
    fonts: { heading: 'inter', body: 'inter', mono: 'jetbrains-mono' },
    radius: 4,
    spacingUnit: 4,
    spacingScale: [2, 4, 6, 8, 12, 16, 20, 24, 32, 48, 64, 128],
  },
  text: {
    display: { fontSize: 28, weight: 600, lineHeight: 1.15, letterSpacing: -0.5 },
    h1: { fontSize: 20, weight: 600, lineHeight: 1.4, letterSpacing: -0.2 },
    h2: { fontSize: 15, weight: 600, lineHeight: 1.47 },
    h3: { fontSize: 13, weight: 600, lineHeight: 1.38 },
    body: { fontSize: 13, lineHeight: 1.54 },
    small: { fontSize: 12, lineHeight: 1.33 },
    caption: { fontSize: 11, weight: 500, letterSpacing: 0.2 },
    mono: { fontSize: 12 },
  },
  look: {
    cardRadius: 6,
    cardShadow: 'none',
    cardStroke: true,
    cardFill: 'surface',
    cardPadding: 12,
    badgeRadius: 4,
    badgeFill: 'surface-alt',
    badgeText: 'text',
    navFill: 'surface',
    tabActive: 'primary',
    rowDividers: true,
    buttonSize: 'sm',
    canvas: 'background',
    kicker: 'muted',
    layout: 'dashboard',
    chart: { line: 'primary', area: 'chart-area', grid: 'border' },
  },
  copy: {
    product: 'Gridwatch',
    navLinks: ['Overview', 'Services', 'Incidents'],
    primary: 'New alert',
    secondary: 'Export',
    ghost: 'View logs',
    inputLabel: 'Filter',
    inputPlaceholder: 'service:api status:5xx',
    badge: 'P2',
    cardMeta: 'P95 LATENCY',
    cardTitle: '182 ms',
    cardBody: '−12 ms vs previous 24 h',
    rowTitle: 'api-gateway',
    rowMeta: 'eu-west-1 · 14 pods',
    rowValue: '99.98%',
    rowIcon: 'database',
    tabs: [['Overview', 'chart'], ['Services', 'layers'], ['Alerts', 'bell'], ['Settings', 'settings']],
    heroBadge: 'ALL SYSTEMS NORMAL',
    heroTitle: 'Production · last 24 hours',
    heroLede: '3 services degraded in the last hour; 0 open incidents.',
    rows: [
      ['p95 latency', 'api-gateway · eu-west-1', '182 ms'],
      ['Error rate', '5xx over all requests', '0.42%'],
      ['Throughput', 'Requests per second', '12.4k'],
    ],
    stat: ['Requests per minute', 'LAST 24 H · UTC'],
  },
})
