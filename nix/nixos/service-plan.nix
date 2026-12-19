# The service plan.
#
# Everything that decides *what* a server instance runs, expressed as plain
# data: the identity it runs under, the argument list, the environment, the
# credential delivery mode, and the assertions that must hold.
#
# Targets opencode 2.x only. The CLI's argument vocabulary, the log levels
# and the absence of the 1.x mDNS flags are all 2.x facts, and the adapter
# rejects any package older than 2.0. There is no compatibility layer for
# 1.x, so a spelling that only 1.x accepted is an error here, not something
# to translate.
#
# The plan is deliberately free of systemd, of the package, and of nixpkgs
# module machinery. The adapter in `default.nix` reads the plan and emits a
# unit. Depth sits here, so the adapter stays thin.
#
# Interface:
#
#   identityOf name options
#     -> { user, group, managedUser, managedGroup, home }
#
#   mkArgv options      -> [ "serve" "--port" ... ]
#   mkSecret options    -> { export, from.file } | { export, from.literal }
#   mkCredential options -> null | { name, path }
#
#   mkServicePlan { name, options }
#     -> { description, identity, workingDirectory, argv, env, configDir,
#          credential, secret, assertions }

{ lib }:

let
  inherit (lib)
    concatMap
    optional
    toLower
    toString
    ;

  # Who the server instance runs as, and whether this module owns that
  # identity. One rule, stated once: the unit, users.users and users.groups
  # all read it from here instead of restating it.
  identityOf =
    name: options:
    let
      serviceName = "opencode-${name}";
      managedUser = options.user == "";
    in
    {
      # A user the module names is a user the module creates. Naming one
      # yourself hands both the user and the group back to the caller.
      user = if managedUser then serviceName else options.user;
      group =
        if options.group != "" then
          options.group
        else if managedUser then
          serviceName
        else
          options.user;

      managedUser = managedUser;
      # The module only creates the group it names. Supplying `group`
      # explicitly means the caller already has one.
      managedGroup = managedUser && options.group == "";

      home = options.workspaceDir;
    };

  # How the password reaches opencode: it reads OPENCODE_PASSWORD and has no
  # way to read a file itself, so one of the two secret sources always has to
  # be turned into that variable before the process starts.
  #
  # There is no username, and no way to switch authentication off. opencode
  # 2.x fixed the username to "opencode" and removed
  # OPENCODE_SERVER_USERNAME, and it has no unauthenticated mode: with no
  # password it invents a random one and never prints it, which answers every
  # request with 401. The assertion below turns a missing secret into an
  # evaluation error rather than a server nothing can talk to.
  mkSecret =
    options:
    let
      auth = options.authentication;
    in
    if auth.passwordFile != "" then
      {
        # Read on every start, from the credential systemd mounts for us.
        export = "OPENCODE_PASSWORD";
        from.file = "$CREDENTIALS_DIRECTORY/opencode-password";
      }
    else
      {
        # Baked into the store. Prefer passwordFile.
        export = "OPENCODE_PASSWORD";
        from.literal = auth.password;
      };

  # The credential, if any, that systemd must hand to the process. A
  # passwordFile is delivered through LoadCredential so the service never
  # needs read access to the secret and the secret never reaches the unit
  # file. A plaintext password needs no credential at all -- see mkSecret.
  mkCredential =
    options:
    if options.authentication.passwordFile != "" then
      {
        name = "opencode-password";
        path = options.authentication.passwordFile;
      }
    else
      null;

  # opencode 2.x accepts exactly these, in lower case. An empty value means
  # "omit the flag" and leaves opencode at its own default.
  logLevels = [
    "all"
    "trace"
    "debug"
    "info"
    "warn"
    "warning"
    "error"
    "fatal"
    "none"
  ];

  mkLogLevelArg =
    name: level:
    if level == "" then
      [ ]
    else
      let
        normalised = toLower level;
      in
      if builtins.elem normalised logLevels then
        [
          "--log-level"
          normalised
        ]
      else
        # opencode rejects anything else with an InvalidValue error and a
        # crash-looping unit, so fail here instead, where the message can
        # name the caller and the accepted values.
        builtins.throw
          "services.opencode.servers.${name}.logLevel: \"${level}\" is not a log level opencode 2.x accepts. Use one of ${toString logLevels}, case-insensitively, or \"\" for opencode's default.";

  # The argument list, in the order the unit must see it. Every element is a
  # separate entry, so the adapter joins them with escapeShellArgs and a
  # value containing a space stays one argument.
  #
  # opencode 2.x's `serve` accepts --hostname, --port, --cors, --service,
  # --stdio and --print-logs. The mDNS flags of 1.x are gone; a server that
  # sets mdns would exit 1 with "Unrecognized flag", so they are not emitted.
  mkArgv =
    name: options:
    [
      "serve"
      "--port"
      (toString options.port)
      "--hostname"
      options.bindHost
    ]
    ++ mkLogLevelArg name options.logLevel
    ++ optional options.printLogs "--print-logs"
    ++ concatMap (o: [
      "--cors"
      o
    ]) options.corsOrigins;
in
rec {
  inherit identityOf;

  mkServicePlan =
    { name, options }:
    let
      identity = identityOf name options;
      secret = mkSecret options;
      credential = mkCredential options;
      auth = options.authentication;
    in
    {
      inherit identity;

      description = "OpenCode Server: ${name}";

      workingDirectory = options.workspaceDir;

      argv = mkArgv name options;

      # Ordered environment variables, minus PATH: the adapter appends
      # PATH=/run/current-system/sw/bin last so MCP servers can find nix, and
      # nothing the caller sets can override it.
      #
      # The port is not here, and nor is the config file: opencode 2.x takes
      # the port from --port, and it has no OPENCODE_SERVER_PORT or
      # OPENCODE_CONFIG_FILE to read -- both are absent from the binary.
      # Configuration is discovered from $XDG_CONFIG_HOME/opencode instead, so
      # the generated file is placed there and that is the only hint the
      # service needs.
      env =
        optional (options.settings != { }) "XDG_CONFIG_HOME=/etc/opencode-${name}"
        ++ map (k: "${k}=${options.extraEnv.${k}}") (builtins.attrNames options.extraEnv);

      # Where the instance's generated configuration has to be written for
      # opencode to find it. null when there are no settings, so the adapter
      # creates nothing and opencode falls back to the user's own
      # configuration directory.
      configDir = if options.settings != { } then "/etc/opencode-${name}" else null;

      # -> LoadCredential entry, when the password comes from a file.
      credential = if credential != null then "${credential.name}:${credential.path}" else null;

      # -> wrapper script, when the password has to be exported.
      secret = secret;

      # Failing loudly beats a unit that starts and quietly serves nothing:
      # opencode 2.x has no unauthenticated mode, so without a password it
      # invents a random one and never prints it.
      assertions = [
        {
          assertion = auth.password != "" || auth.passwordFile != "";
          message = "services.opencode.servers.${name}: opencode 2.x always authenticates and has no unauthenticated mode, so set authentication.password or authentication.passwordFile. Without one the server invents a random password and never prints it, which locks every request out of it.";
        }
        {
          assertion = options.port >= 1 && options.port <= 65535;
          message = "services.opencode.servers.${name}.port must be between 1 and 65535";
        }
      ];
    };
}
