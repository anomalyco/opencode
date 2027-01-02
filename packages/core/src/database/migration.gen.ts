import type { DatabaseMigration } from "./migration.js"
import m00 from "./migration/20260127222353_familiar_lady_ursula.js"
import m01 from "./migration/20260211171708_add_project_commands.js"
import m02 from "./migration/20260213144116_wakeful_the_professor.js"
import m03 from "./migration/20260225215848_workspace.js"
import m04 from "./migration/20260227213759_add_session_workspace_id.js"
import m05 from "./migration/20260228203230_blue_harpoon.js"
import m06 from "./migration/20260303231226_add_workspace_fields.js"
import m07 from "./migration/20260309230000_move_org_to_state.js"
import m08 from "./migration/20260312043431_session_message_cursor.js"
import m09 from "./migration/20260323234822_events.js"
import m10 from "./migration/20260410174513_workspace-name.js"
import m11 from "./migration/20260413175956_chief_energizer.js"
import m12 from "./migration/20260423070820_add_icon_url_override.js"
import m13 from "./migration/20260427172553_slow_nightmare.js"
import m14 from "./migration/20260428004200_add_session_path.js"
import m15 from "./migration/20260501142318_next_venus.js"
import m16 from "./migration/20260504145000_add_sync_owner.js"
import m17 from "./migration/20260507164347_add_workspace_time.js"
import m18 from "./migration/20260510033149_session_usage.js"
import m19 from "./migration/20260511000411_data_migration_state.js"
import m20 from "./migration/20260511173437_session-metadata.js"
import m21 from "./migration/20260601010001_normalize_storage_paths.js"
import m22 from "./migration/20260601202201_amazing_prowler.js"
import m23 from "./migration/20260602002951_lowly_union_jack.js"
import m24 from "./migration/20260602182828_add_project_directories.js"
import m25 from "./migration/20260603001617_session_message_projection_indexes.js"
import m26 from "./migration/20260603040000_session_message_projection_order.js"
import m27 from "./migration/20260603141458_session_input_inbox.js"
import m28 from "./migration/20260603160727_jittery_ezekiel_stane.js"
import m29 from "./migration/20260604172448_event_sourced_session_input.js"
import m30 from "./migration/20260605003541_add_session_context_snapshot.js"
import m31 from "./migration/20260605042240_add_context_epoch_agent.js"
import m32 from "./migration/20260611035744_credential.js"
import m33 from "./migration/20260611192811_lush_chimera.js"
import m34 from "./migration/20260612174303_project_dir_strategy.js"
import m35 from "./migration/20260622142730_simplify_session_context_epoch.js"
import m36 from "./migration/20260622170816_reset_v2_session_state.js"
import m37 from "./migration/20260622202450_simplify_session_input.js"
import m38 from "./migration/20260804233008_loose_psylocke.js"
import m39 from "./migration/20260805200742_import_legacy_credentials.js"
import m40 from "./migration/20260808023530_workspace_domain.js"
import m41 from "./migration/20260811161259_execution_claim_attempts.js"
import m42 from "./migration/20260812181746_session_inbox.js"
import m43 from "./migration/20260812213948_worktree.js"
import m44 from "./migration/20260819222447_session_viewed_state.js"
import m45 from "./migration/20260823191254_nullable_workspace_binding.js"
import m46 from "./migration/20260910120000_clear_v1_session_permission.js"
import m47 from "./migration/20260923013825_project_time_active.js"
import m48 from "./migration/20261007190000_azure_cli_external_credential.js"
import m49 from "./migration/20261010180456_project_time_archived.js"
import m50 from "./migration/20261024002554_session_allowance.js"
import m51 from "./migration/20261024175301_drop_session_allowance.js"
import m52 from "./migration/20261025123711_blob.js"
import m53 from "./migration/20261025154125_drop_session_pending.js"
import m54 from "./migration/20261026223005_schedule.js"
import m55 from "./migration/20261029002625_session_part.js"
import m56 from "./migration/20261029073502_session_time_busy.js"
import m57 from "./migration/20261029165540_schedule_checks.js"
import m58 from "./migration/20261030054400_job.js"
import m59 from "./migration/20261116043204_automation.js"
import m60 from "./migration/20261116181958_automation_event_position.js"
import m61 from "./migration/20261116213417_automation_active_index.js"
import m62 from "./migration/20261119211416_machine.js"
import m63 from "./migration/20261120004954_machine-key.js"
import m64 from "./migration/20261123115523_space.js"
import m65 from "./migration/20261125001949_artifact.js"
import m66 from "./migration/20261125002931_artifact-provider.js"
import m67 from "./migration/20261130201611_blob_catalog.js"
import m68 from "./migration/20261201211559_inbox_wake_on_restart.js"
import m69 from "./migration/20261202041631_blob_hash.js"
import m70 from "./migration/20261202051500_blob_hash_cleanup.js"
import m71 from "./migration/20261203211648_session_parent_time_updated.js"
import m72 from "./migration/20261206024613_codemode_repl.js"
import m73 from "./migration/20261206082423_codemode_repl_metadata.js"
import m74 from "./migration/20261209143635_add_env_secret.js"
import m75 from "./migration/20261209191917_session_media_blobs.js"
import m76 from "./migration/20261210063519_automation_timeout.js"
import m77 from "./migration/20261211112203_session_asset.js"
import m78 from "./migration/20261218030000_session_doorbell.js"
import m79 from "./migration/20261220221803_clear_env_secret.js"
import m80 from "./migration/20261228052453_tool_state.js"
import m81 from "./migration/20261231175924_stiff_scarecrow.js"
import m82 from "./migration/20261231235606_rehome_stranded_automations.js"
import m83 from "./migration/20270101005304_automation_outcome_meta.js"
import m84 from "./migration/20270101011822_device_linked_worker.js"
import m85 from "./migration/20270101023548_session_v2_indexes.js"
import m86 from "./migration/20270102042713_device_table.js"
import m87 from "./migration/20270102054232_device_separate_rows.js"
import m88 from "./migration/20270102061541_claim_pid.js"

export const migrations = [
  m00,
  m01,
  m02,
  m03,
  m04,
  m05,
  m06,
  m07,
  m08,
  m09,
  m10,
  m11,
  m12,
  m13,
  m14,
  m15,
  m16,
  m17,
  m18,
  m19,
  m20,
  m21,
  m22,
  m23,
  m24,
  m25,
  m26,
  m27,
  m28,
  m29,
  m30,
  m31,
  m32,
  m33,
  m34,
  m35,
  m36,
  m37,
  m38,
  m39,
  m40,
  m41,
  m42,
  m43,
  m44,
  m45,
  m46,
  m47,
  m48,
  m49,
  m50,
  m51,
  m52,
  m53,
  m54,
  m55,
  m56,
  m57,
  m58,
  m59,
  m60,
  m61,
  m62,
  m63,
  m64,
  m65,
  m66,
  m67,
  m68,
  m69,
  m70,
  m71,
  m72,
  m73,
  m74,
  m75,
  m76,
  m77,
  m78,
  m79,
  m80,
  m81,
  m82,
  m83,
  m84,
  m85,
  m86,
  m87,
  m88,
] satisfies DatabaseMigration.Migration[]
