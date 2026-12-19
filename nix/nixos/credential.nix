# Credential delivery.
#
# opencode reads the password from OPENCODE_PASSWORD and has no way to read a
# file itself, so a passwordFile always has to be turned into that variable
# before the process starts. That transformation lives here, behind one seam,
# so the unit never has to know which delivery mode is in play.
#
# Interface:
#
#   deliver pkgs { name, command, secret, credential }
#     -> { execStart, loadCredential }
#
# `command` is the complete command line the adapter composed, so this module
# never chooses a package: that is the adapter's decision, made from
# `services.opencode.package`. A null loadCredential means no LoadCredential
# entry in the unit, and execStart is always a string path, never a
# derivation.
#
# Two adapters sit behind the seam, which is what makes it real: adding a third
# delivery mode adds an adapter rather than an edit in two places. Each adapter
# sees the same inputs and returns the same shape, so the caller needs no
# branch of its own.

{ lib }:

let
  inherit (lib) escapeShellArg findFirst;

  # systemd wants a plain string for ExecStart, so coerce the store path.
  strPath = p: "${p}";

  # Adapter 1: the password is a file, so systemd mounts it as a credential
  # and the wrapper reads it on every start.  The secret stays out of the
  # world-readable unit file and out of the store.
  fromFile = pkgs: name: command: secret: planCredential: {
    execStart = strPath (
      pkgs.writeShellScript "opencode-${name}" ''
        export ${secret.export}="$(cat "${secret.from.file}")"
        exec ${command}
      ''
    );
    loadCredential = planCredential;
  };

  # Adapter 2: the password is a literal, so it is baked into a store path.
  # escapeShellArg rather than a quoted interpolation: a password containing
  # a single quote used to end the assignment early and run the remainder.
  fromLiteral = pkgs: name: command: secret: planCredential: {
    execStart = strPath (
      pkgs.writeShellScript "opencode-${name}" ''
        export ${secret.export}=${escapeShellArg secret.from.literal}
        exec ${command}
      ''
    );
    loadCredential = null;
  };

  # Precedence in one list: a file beats a literal. findFirst takes the first
  # adapter that accepts the secret.
  adapters = pkgs: [
    {
      accepts = secret: secret ? from.file;
      run = fromFile pkgs;
    }
    {
      accepts = secret: secret ? from.literal;
      run = fromLiteral pkgs;
    }
  ];
in
rec {
  inherit adapters;

  deliver =
    pkgs:
    {
      name,
      command,
      secret,
      credential ? null,
    }:
    let
      candidates = adapters pkgs;
      adapter = findFirst (a: a.accepts secret) (builtins.head candidates) candidates;
    in
    adapter.run name command secret credential;
}
