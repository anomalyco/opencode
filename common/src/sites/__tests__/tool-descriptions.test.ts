import { describe, expect, test } from 'bun:test'

import { SITE_TOOL_SPECS } from '../tools'

/**
 * Reported 2026-10-15 as a GDPR complaint: "There is no documented pathway to
 * permanently delete data... no 'delete site' or 'wipe data' operation
 * available in the tooling", listing unpublish and "create a new site" as the
 * only dispositions.
 *
 * The complaint is right about the tools and wrong about the product. Erasure
 * has always existed — Delete site in the Sites panel calls
 * `DELETE /api/sites/:siteId`, which erases the Worker and its secrets, the D1
 * database, the R2 bucket and its objects, the custom domains and the site row
 * (`eraseSiteResources`) — but no `sites_*` description mentioned it, and
 * `sites_set_published` ended its retention sentence with no onward pointer. So
 * an agent asked how to remove a site's data had no true answer in its tools
 * and reported a gap that is not there.
 *
 * The fix is a description, not a tool: an agent must be able to name the
 * control, and must never be handed the control itself. Deleting someone's
 * database and bucket is a decision for the person, behind the panel's confirm.
 */
describe('the Sites tool surface', () => {
  const byName = new Map(SITE_TOOL_SPECS.map((spec) => [spec.name, spec]))

  test('hands the model no way to destroy a site, a database, a bucket or a secret value', () => {
    for (const spec of SITE_TOOL_SPECS) {
      expect(spec.name).not.toMatch(/delete|destroy|erase|wipe|purge|drop/i)
    }
    // `sites_set_secret` rotates a value; nothing removes storage or a project.
    expect([...byName.keys()].sort()).toEqual([
      'sites_add_storage',
      'sites_create',
      'sites_deploy',
      'sites_enable_auth',
      'sites_inspect',
      'sites_list',
      'sites_prepare_next',
      'sites_prepare_realtime',
      'sites_set_published',
      'sites_set_secret',
    ])
  })
})
