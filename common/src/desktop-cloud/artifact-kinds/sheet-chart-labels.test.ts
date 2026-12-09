import { expect, test } from 'bun:test'
import type { SheetChart, Workbook } from './sheet'
import { SheetEngine } from './sheet-formula'
import { chartSpecFor } from './sheet-ops'

// DA-022: a chart's x labels read as the grid shows their cells (`mmm yyyy` → "Dec 2026"), not raw dates.
const month = (v: number) => ({ v, fmt: 'date' as const, pattern: 'mmm yyyy' })

test('x labels use the source cells’ pattern, and a blank x row is skipped', () => {
  const book: Workbook = {
    version: 1,
    title: 'Dated',
    tabs: [{ id: 'd', name: 'D', cells: { A1: { v: 'Month' }, B1: { v: 'Costs' }, A2: month(46357), B2: { v: 212000 }, B3: { v: 1 }, A4: month(46327), B4: { v: 204000 }, A5: { v: 'Total' }, B5: { v: 9 } } }],
  }
  const chart: SheetChart = { id: 'c', anchor: 'E1', spec: { type: 'bar', range: 'A1:B5' } }
  const spec = chartSpecFor(book, SheetEngine.build(book), 'd', chart)!
  expect(spec.data).toEqual([{ x: 'Dec 2026', s1: 212000 }, { x: 'Nov 2026', s1: 204000 }, { x: 'Total', s1: 9 }])
})

test('x labels use the cells’ pattern when the series run in rows', () => {
  const book: Workbook = {
    version: 1,
    title: 'Rows',
    tabs: [{ id: 'r', name: 'R', cells: { A1: { v: 'Month' }, B1: month(46357), C1: month(46327), A2: { v: 'Costs' }, B2: { v: 3 }, C2: { v: 5 } } }],
  }
  const chart: SheetChart = { id: 'c', anchor: 'E1', spec: { type: 'bar', range: 'A1:C2', seriesIn: 'rows' } }
  expect(chartSpecFor(book, SheetEngine.build(book), 'r', chart)!.data.map((row) => row.x)).toEqual(['Dec 2026', 'Nov 2026'])
})
