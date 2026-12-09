import { describe, expect, test } from 'bun:test'

import {
  fromGravitySlug,
  gravityPlacementForClient,
  toGravitySlug,
} from './gravity-placement-slugs'

const wire = (id: string, client: 'browser' | 'hosted_desktop' | 'native') =>
  toGravitySlug(gravityPlacementForClient(id, client))

describe('gravityPlacementForClient (COD-2257)', () => {
  test('hosted Desktop sends each Web workspace slot as a Desktop slug', () => {
    expect(wire('Inline-After-Agent-Web', 'hosted_desktop')).toBe(
      'Desktop-Inline-Chat',
    )
    expect(wire('Above-Input-Web', 'hosted_desktop')).toBe('Desktop-Below-Chat')
    expect(wire('Inline-Link-After-Agent-Web', 'hosted_desktop')).toBe(
      'Inline-Link-After-Agent-Desktop',
    )
    expect(wire('Desktop-Billboard-Sidebar:web', 'hosted_desktop')).toBe(
      'Sidebar-Desktop',
    )
    expect(wire('Inline-After-Buffy-Web', 'hosted_desktop')).toBe(
      'Inline-After-Buffy-Desktop',
    )
  })

  test('browsers keep the Web slugs', () => {
    expect(wire('Desktop-Billboard-Sidebar:web', 'browser')).toBe('Sidebar-Web')
    expect(wire('Inline-After-Buffy-Web', 'browser')).toBe(
      'Inline-After-Buffy-Web',
    )
    expect(wire('Inline-Link-After-Agent-Web', 'browser')).toBe(
      'Inline-Link-After-Agent-Web',
    )
  })

  test('only listed ids move, and inherited object keys are not slugs', () => {
    expect(gravityPlacementForClient('toString', 'hosted_desktop')).toBe(
      'toString',
    )
    expect(gravityPlacementForClient('Inline-After-Buffy-iOS', 'native')).toBe(
      'Inline-After-Buffy-iOS',
    )
  })

  test('the Desktop slugs Gravity echoes resolve back to an id we know', () => {
    expect(fromGravitySlug('Sidebar-Desktop')).toBe('Desktop-Billboard-Sidebar')
    expect(
      gravityPlacementForClient('Inline-After-Buffy-Web', 'hosted_desktop'),
    ).toBe(fromGravitySlug('Inline-After-Buffy-Desktop'))
  })
})
