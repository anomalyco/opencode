# The NixOS adapter.
#
# Options in, one systemd unit per server instance out.  Every decision about
# *what* runs lives in ./service-plan.nix; this file only knows how to emit
# that decision as a unit, a user, and a group.  Keeping the split sharp is
# what lets the plan be evaluated on its own, without a system closure.

{
  config,
  lib,
  pkgs,
  ...
}:

with lib;

let
  cfg = config.services.opencode;
  plan = import ./service-plan.nix { inherit lib; };
  credential = import ./credential.nix { inherit lib; };

  # This module targets opencode 2.x and nothing else, so a package older
  # than 2.0 is rejected here rather than allowed to run a command line it
  # cannot parse. The failure is at evaluation, where the message can name
  # the offending package, instead of a unit that exits 1 and crash-loops.
  #
  # The known incompatibilities are all fatal, not degraded:
  #
  #   log level   1.x: "DEBUG" | "INFO" | "WARN" | "ERROR"
  #               2.x: "all" | "trace" | "debug" | "info" | "warn" |
  #                    "warning" | "error" | "fatal" | "none"
  #   mDNS        1.x: --mdns, --mdns-domain. 2.x removed both flags
  #               entirely; passing either exits 1 with "Unrecognized flag".
  requireOpenCode2 =
    package:
    assert
      lib.isDerivation package
      || throw "services.opencode.package: expected a derivation, got ${builtins.typeOf package}.";
    let
      version = package.version or null;
      name = package.name or package.pname or "the opencode package";
    in
    if version == null then
      throw "services.opencode.package: cannot read a version from ${name}, so 2.x compliance cannot be checked. This module requires opencode 2.x."
    else
      let
        major = lib.versions.major version;
      in
      if lib.toInt major < 2 then
        throw "services.opencode.package: ${name} is opencode ${version}, but this module requires opencode 2.x or newer. opencode 1.x takes a different --log-level vocabulary and still supports --mdns, both of which 2.x removed."
      else
        package;

  mkPackage = requireOpenCode2 cfg.package;

  mkPlan =
    n: s:
    plan.mkServicePlan {
      name = n;
      options = s;
    };

  # Directives the module always wins on. Everything else in the unit is the
  # caller's to set through serviceConfig, so the forced set is stated once,
  # here, rather than implied by a merge order.
  #
  # `Restart` is NOT in this set: it belongs to the first (defaults) block so
  # a caller can override it, as it always could.
  forcedDirectives = {
    Type = "exec";
    ExecStartPre = [ "" ];
    User = null;
    Group = null;
    ExecStart = null;
    LoadCredential = null;
    WorkingDirectory = null;
    Environment = null;
  };
in
{
  options.services.opencode = {
    package = mkOption {
      type = types.package;
      default = pkgs.opencode;
      description = ''
        opencode package used to run every server instance. Must be opencode
        2.x or newer: the generated command line and log levels are 2.x
        vocabulary, and an older package fails evaluation rather than
        crashing the unit.

        Keep this equal to the version of the `opencode` CLI (and any other
        client) sharing the same database: opencode runs its SQLite
        migrations on startup and does not tolerate a schema newer than the
        code writing to it. A server one minor behind its client fails every
        prompt with a NOT NULL constraint violation on `session_message.seq`.
      '';
    };

    # Defaults for every server option. An instance that does not set an
    # option inherits it from here, so "one rule for shared defaults" holds
    # across the whole interface instead of the three options that used to
    # reach through to it.
    defaultOptions = {
      workspaceDir = mkOption {
        type = types.path;
        default = "/";
        description = "Default working directory for all server instances.";
      };

      port = mkOption {
        type = types.int;
        default = 4096;
        description = "Default HTTP listen port for all server instances.";
      };

      bindHost = mkOption {
        type = types.str;
        default = "127.0.0.1";
        description = "Default network interface for all server instances.";
      };

      corsOrigins = mkOption {
        type = types.listOf types.str;
        default = [ ];
        description = "Default CORS origins for all server instances.";
      };

      logLevel = mkOption {
        type = types.str;
        default = "";
        description = ''
          Default log level for all server instances. Empty string uses
          opencode's default (info). Accepted values, case-insensitively:
          all, trace, debug, info, warn, warning, error, fatal, none.

          Anything else fails evaluation rather than the unit: opencode
          rejects an unknown level with an InvalidValue error, which
          crash-loops the service.
        '';
      };

      printLogs = mkOption {
        type = types.bool;
        default = false;
        description = "Default stderr logging for all server instances.";
      };

      extraEnv = mkOption {
        type = types.attrsOf types.str;
        default = { };
        description = "Default extra environment for all server instances.";
      };
    };

    servers = mkOption {
      type = types.attrsOf (
        types.submodule {
          options = {
            enable = mkOption {
              type = types.bool;
              default = false;
              description = "Whether to enable this opencode server instance.";
            };

            workspaceDir = mkOption {
              type = types.path;
              default = cfg.defaultOptions.workspaceDir;
              description = "Working directory for the server process.";
            };

            port = mkOption {
              type = types.int;
              default = cfg.defaultOptions.port;
              description = "HTTP listen port.";
            };

            bindHost = mkOption {
              type = types.str;
              default = cfg.defaultOptions.bindHost;
              description = "Network interface to bind to.";
            };

            corsOrigins = mkOption {
              type = types.listOf types.str;
              default = cfg.defaultOptions.corsOrigins;
              description = "Allowed CORS origins for this server.";
            };

            authentication = mkOption {
              description = ''
                HTTP basic authentication for this server.

                opencode 2.x has no unauthenticated mode: a server started
                without a password generates a random one and never prints it,
                which locks every API call out of the server, so one of the two
                options below is required. The username is always `opencode`:
                opencode 2.x removed `OPENCODE_SERVER_USERNAME` and hardcodes
                it, so there is nothing here to set.
              '';
              default = { };
              type = types.submodule {
                options = {
                  password = mkOption {
                    type = types.str;
                    default = "";
                    description = ''
                      Password in plain text. Prefer `passwordFile` for secrets:
                      this value is baked into the unit file, which is
                      world-readable.
                    '';
                  };

                  passwordFile = mkOption {
                    type = types.str;
                    default = "";
                    description = ''
                      Path to a file whose entire contents are the password,
                      e.g. `config.sops.secrets.foo.path` for sops-nix.

                      The file is handed to the service through systemd's
                      `LoadCredential`, so the service does not need read access
                      to the secret itself, and the password is not written into
                      the unit file.
                    '';
                  };
                };
              };
            };

            settings = mkOption {
              type = types.attrs;
              default = { };
              example = {
                model = "anthropic/claude-sonnet-4-20250514";
              };
              description = ''
                opencode configuration for this instance, written as JSONC to
                `/etc/opencode-<name>/opencode/opencode.jsonc` and read through
                `XDG_CONFIG_HOME`.

                opencode 2.x has no `OPENCODE_CONFIG_FILE` and ignores
                `/etc/opencode/opencode.jsonc`; it discovers configuration
                from `$XDG_CONFIG_HOME/opencode`, so the generated file has to
                be placed where it will be looked for. With no settings nothing
                is written and opencode falls back to the configuration
                directory of the user it runs as.
              '';
            };

            extraEnv = mkOption {
              type = types.attrsOf types.str;
              default = cfg.defaultOptions.extraEnv;
              description = "Extra environment variables for this server.";
            };

            user = mkOption {
              type = types.str;
              default = "";
              description = ''
                System user the service runs as. Defaults to
                'opencode-<name>' if empty. Set this and the module creates
                neither the user nor the group — supply both yourself.
              '';
            };

            group = mkOption {
              type = types.str;
              default = "";
              description = ''
                System group the service runs as. Defaults to the effective
                user's own group. Set this and the module creates no group —
                supply one yourself.
              '';
            };

            logLevel = mkOption {
              type = types.str;
              default = cfg.defaultOptions.logLevel;
              description = ''
                Log level for this server instance. Empty string uses
                opencode's default (info). Accepted values, case-insensitively:
                all, trace, debug, info, warn, warning, error, fatal, none.

                Anything else fails evaluation rather than the unit: opencode
                rejects an unknown level with an InvalidValue error, which
                crash-loops the service.
              '';
            };

            printLogs = mkOption {
              type = types.bool;
              default = cfg.defaultOptions.printLogs;
              description = "Print logs to stderr (captured by systemd journal).";
            };

            serviceConfig = mkOption {
              type = types.attrs;
              default = { };
              description = ''
                Custom systemd service directives, merged under the ones the
                module forces. Any directive may be set; the following are
                always taken from the module and cannot be overridden:

                `Type`, `ExecStartPre`, `User`, `Group`, `ExecStart`,
                `LoadCredential`, `WorkingDirectory` and `Environment`.

                Commonly useful here: `After`, `Wants`, `Requires`,
                `Restart`, `RestartSec`, `SupplementaryGroups`,
                `MemoryMax`, `Nice`, `IOSchedulingClass`.
              '';
            };
          };
        }
      );
      default = { };
      description = "Named opencode server instances.";
    };
  };

  config =
    let
      # Only enabled instances take part: a disabled one is inert, so its
      # misconfiguration must not block the build.
      enabled = filterAttrs (n: s: s.enable) cfg.servers;
    in
    mkIf (cfg.servers != { }) {
      assertions = concatMap (s: s.assertions) (mapAttrsToList (n: s: mkPlan n s) enabled);

      users.users = mapAttrs' (
        n: s:
        let
          i = plan.identityOf n s;
        in
        lib.nameValuePair i.user {
          isSystemUser = true;
          group = i.group;
          home = i.home;
          createHome = false;
        }
      ) (filterAttrs (n: s: s.enable && (plan.identityOf n s).managedUser) cfg.servers);

      users.groups = mapAttrs' (
        n: s:
        let
          i = plan.identityOf n s;
        in
        lib.nameValuePair i.group { }
      ) (filterAttrs (n: s: s.enable && (plan.identityOf n s).managedGroup) cfg.servers);

      # opencode discovers its configuration from $XDG_CONFIG_HOME/opencode, so
      # the generated file has to be placed there rather than at the path the
      # docs still advertise. Read-only: the service never writes it back.
      environment.etc = mapAttrs' (
        n: s:
        lib.nameValuePair "opencode-${n}/opencode/opencode.jsonc" {
          source = pkgs.writeText "opencode-${n}.json" (builtins.toJSON s.settings);
        }
      ) (filterAttrs (n: s: s.enable && s.settings != { }) cfg.servers);

      systemd.services = mapAttrs' (
        n: s:
        let
          i = plan.identityOf n s;
          p = mkPlan n s;
          # The command line is composed here, from the package the caller chose
          # and that the version gate just validated, so credential.nix never
          # picks a package of its own.
          command = "${mkPackage}/bin/opencode ${escapeShellArgs p.argv}";
          delivered = credential.deliver pkgs {
            name = n;
            inherit command;
            secret = p.secret;
            credential = p.credential;
          };
        in
        lib.nameValuePair "opencode-${n}" {
          description = p.description;
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ];

          # `Restart` and the other caller-serviceable defaults sit in the first
          # block only, so `serviceConfig` can override them.
          serviceConfig = {
            Type = "exec";
            ExecStartPre = [ "" ];
            Restart = "on-failure";
          }
          // s.serviceConfig
          // forcedDirectives
          // {
            User = i.user;
            Group = i.group;
            ExecStart = delivered.execStart;

            # sops-nix secrets are root-owned 0400, but the service runs as an
            # unprivileged user. LoadCredential hands the file to the service
            # through $CREDENTIALS_DIRECTORY, owned by the service user, so the
            # secret never has to be made user-readable to be readable.
            LoadCredential = optional (delivered.loadCredential != null) delivered.loadCredential;

            WorkingDirectory = p.workingDirectory;

            Environment = p.env ++ [ "PATH=/run/current-system/sw/bin" ];
          };
        }
      ) (filterAttrs (n: s: s.enable) cfg.servers);
    };
}
