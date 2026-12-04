import type { NavigationSettings, SeedInput } from "./model"

/**
 * Settings for the first enable, from the current layout. The Consolidated prototype forces the vertical sidebar, so it
 * decides first.
 */
export function seedNavigation(input: SeedInput): NavigationSettings {
  return { ...input.current, ...seed(input), enabled: true, seeded: true }
}

function seed(input: SeedInput): Partial<NavigationSettings> {
  if (input.sidebarOrganize === "consolidated") return consolidated(input)

  if (input.tabLayout === "horizontal") return { mode: "tabs", tabPosition: "top" }

  if (input.tabLayout === "inbox") {
    return {
      mode: "sessions",
      groupBy: "status",
      rowDetails: "detailed",
      archived: true,
      runningAtBottom: true,
      rowActions: ["archive"],
    }
  }

  if (input.sidebarOrganize === "recent") return { mode: "sessions", groupBy: "none", show: "week", rowActions: [] }

  if (input.sidebarOrganize === "customize") {
    return { mode: "sessions", groupBy: "project", subagents: input.customizeSubagents }
  }

  return { mode: "tabs", tabPosition: "side" }
}

function consolidated(input: SeedInput): Partial<NavigationSettings> {
  if (input.prototypeNavigation === "tabs") {
    return { mode: "tabs", tabPosition: input.tabLayout === "horizontal" ? "top" : "side" }
  }

  return { mode: "sessions", groupBy: input.prototypeGrouping, show: "week" }
}
