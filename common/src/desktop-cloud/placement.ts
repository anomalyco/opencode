/**
 * When a chat belongs on the user's computer rather than in Cloud. The chat's own agent decides:
 * Desktop offers `move_to_cloud` on the computer, and Cloud offers `continue_locally` to a run
 * Desktop submitted. Both tools carry this guidance in their descriptions, so every harness that
 * gets a tool gets the guidance too.
 */
export const PLACEMENT_GUIDANCE =
  'Decide in your first step: a later move takes only the files. ' +
  'Cloud is for long work the user leaves, parallel work, risky installs and site deploys. ' +
  "The user's computer is for work that needs it: its hardware, devices, Docker, VPN, localhost, sign-ins, files outside the project. " +
  'Do what the user says. If unsure, stay. Move at most once per message. ' +
  'After the call, continue the same task in the new place. Do not stop or announce the move.'

/** The run event a Cloud run writes when its agent asks to continue on the user's computer. */
export const HANDOFF_REQUEST_EVENT = 'handoff_request'
