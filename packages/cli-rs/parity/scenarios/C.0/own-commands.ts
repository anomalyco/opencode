// opencode-native's own subcommand, `plugin types`, which the TypeScript CLI does not have
// (`parity/deviations/F16-script-plugins.md`): each shell's completion script lists it under `plugin` and defines its
// handler, which these masks take out of both sides before they are compared. Every other command keeps its place.
export const ownCommands = {
  bash: [
    {
      pattern: /^      types\)\n        _opencode_plugin_types "\$i"\n        return\n        ;;\n/gm,
      replacement: "",
    },
    { pattern: /(compgen -W 'list add check update remove) types'/g, replacement: "$1'" },
    { pattern: /\n_opencode_plugin_types\(\)\n\{[\s\S]*?\n\}\n/g, replacement: "" },
  ],
  fish: [
    {
      pattern: /^complete -c opencode -n '__fish_seen_subcommand_from plugin; and not __fish_seen_subcommand_from [^']*' -f -a 'types' .*\n/gm,
      replacement: "",
    },
    {
      pattern: /^complete -c opencode -n '__fish_seen_subcommand_from plugin; and __fish_seen_subcommand_from types' .*\n/gm,
      replacement: "",
    },
    {
      pattern: /(__fish_seen_subcommand_from plugin; and not __fish_seen_subcommand_from [^']*) types'/g,
      replacement: "$1'",
    },
  ],
  powershell: [
    { pattern: /^    @\{ name = 'types'; description = '[^']*' \}\n/gm, replacement: "" },
    { pattern: /^\$global:_opencode_Completions\['plugin types'\] = @\{[\s\S]*?\n\}\n/gm, replacement: "" },
  ],
  zsh: [
    { pattern: /^    'types:[^']*'\n/gm, replacement: "" },
    { pattern: /^        types\)\n          _opencode_plugin_types\n          ;;\n/gm, replacement: "" },
    { pattern: /\n_opencode_plugin_types\(\) \{[\s\S]*?\n\}\n/g, replacement: "" },
  ],
}
