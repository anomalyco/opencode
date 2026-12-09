import { describe, expect, test } from 'bun:test'
import { parseWorkbook, type SheetChart, type Workbook } from './sheet'
import { SheetEngine } from './sheet-formula'
import { chartSpecFor } from './sheet-ops'

// Month | Revenue | Costs | Margin: a chart of cost by month skips Revenue (DA-021).
const workbook: Workbook = {
  version: 1,
  title: 'P&L',
  tabs: [
    {
      id: 'pl',
      name: 'P&L',
      cells: {
        A1: { v: 'Month' }, B1: { v: 'Revenue' }, C1: { v: 'Costs' }, D1: { v: 'Margin' },
        A2: { v: 'Jan' }, B2: { v: 10 }, C2: { v: 4 }, D2: { v: 6 },
        A3: { v: 'Feb' }, B3: { v: 12 }, C3: { v: 5 }, D3: { v: 7 },
      },
    },
  ],
}
const engine = SheetEngine.build(workbook)
const chart = (spec: Partial<SheetChart['spec']>): SheetChart => ({ id: 'c', anchor: 'F1', spec: { type: 'bar', range: 'A1:A3', ...spec } })

describe('chart series from non-adjacent columns', () => {
  test('range gives the x labels, series adds Costs alone', () => {
    const spec = chartSpecFor(workbook, engine, 'pl', chart({ series: ['C1:C3'] }))!
    expect(spec.series).toEqual([{ key: 's1', label: 'Costs' }])
    expect(spec.data).toEqual([{ x: 'Jan', s1: 4 }, { x: 'Feb', s1: 5 }])
  })
  test('series follow the columns already in range, in order', () => {
    const spec = chartSpecFor(workbook, engine, 'pl', chart({ range: 'A1:B3', series: ['D1:D3'] }))!
    expect(spec.series.map((s) => s.label)).toEqual(['Revenue', 'Margin'])
    expect(spec.data[1]).toEqual({ x: 'Feb', s1: 12, s2: 7 })
  })
  test('a range of one column with no series draws nothing, as before', () => {
    expect(chartSpecFor(workbook, engine, 'pl', chart({}))).toBeNull()
  })
  test('the schema accepts series and refuses a bad range in it', () => {
    const withSeries = (series: unknown) => ({ ...workbook, tabs: [{ ...workbook.tabs[0], charts: [{ ...chart({}), spec: { type: 'bar', range: 'A1:A3', series } }] }] })
    expect(parseWorkbook(withSeries(['C1:C3', "'P&L'!D1:D3"])).ok).toBe(true)
    expect(parseWorkbook(withSeries(['nope'])).ok).toBe(false)
    expect(parseWorkbook(withSeries([])).ok).toBe(false)
  })
})
