# Linux-only port of the stable package in upstream's flake.nix, built with
# buildRustPackage instead of crane.
{
  lib,
  stdenv,
  rustPlatform,
  fetchFromGitHub,
  cmake,
  pkg-config,
  makeWrapper,
  installShellFiles,
  writeShellScript,
  symlinkJoin,
  vulkan-loader,
  wayland,
  libxkbcommon,
  libxcb,
  libx11,
  libxcursor,
  libxi,
  fontconfig,
  freetype,
  alsa-lib,
  alsa-lib-with-plugins,
  alsa-plugins,
  dbus,
  webkitgtk_4_1,
  glib-networking,
  pipewire,
  libpulseaudio,
  gst_all_1,
  gsettings-desktop-schemas,
  gtk3,
  sqlite,
}:
let
  version = "0.54.0";

  # webkitgtk and the GPU and audio stacks are opened with dlopen, so they
  # never show up as link-time dependencies.
  runtimeLibraries = [
    vulkan-loader
    wayland
    libxkbcommon
    libxcb
    libx11
    libxcursor
    libxi
    fontconfig
    freetype
    alsa-lib
    dbus
    webkitgtk_4_1
    glib-networking
  ];

  # Soloist runs a downloaded binary through the Nix loader with the audio
  # libraries; without host overrides it needs a client.conf for its
  # preflight.
  soloistLauncher = writeShellScript "sonora-soloist" ''
    if [[ $HOME && ! -v PIPEWIRE_CONFIG_DIR && ! -v PIPEWIRE_CONFIG_PREFIX && ! -v PIPEWIRE_CONFIG_NAME ]]; then
      for config in "''${XDG_CONFIG_HOME:-$HOME/.config}"/pipewire/{client.conf,client.conf.d/*.conf} \
        "$HOME"/.config/pipewire/{client.conf,client.conf.d/*.conf} \
        /{etc,usr/share}/pipewire/{client.conf,client.conf.d/*.conf}; do
        [[ -r $config ]] && break
      done
      [[ -r $config ]] || export PIPEWIRE_CONFIG_DIR=${pipewire}/share/pipewire
    fi
    exec ${stdenv.cc.bintools.dynamicLinker} \
      --library-path ${
        lib.makeLibraryPath [
          stdenv.cc.cc.lib
          pipewire
          libpulseaudio
        ]
      } "$@"
  '';

  # WebKit plays a page's media through GStreamer and aborts its web process
  # without an audio sink; autoaudiosink lives in gst-plugins-good.
  gstPluginPath = lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" (
    with gst_all_1;
    [
      gstreamer
      gst-plugins-base
      gst-plugins-good
    ]
  );

  # WebKit reads its font settings from org.gnome.desktop.interface; without
  # the schema its fallbacks mismeasure text in sign-in pages.
  gsettingsSchemas =
    lib.concatMapStringsSep ":" (package: "${package}/share/gsettings-schemas/${package.name}")
      [
        gsettings-desktop-schemas
        gtk3
      ];

  alsaPluginDirectory = symlinkJoin {
    name = "sonora-alsa-plugins";
    paths = [
      "${pipewire}/lib/alsa-lib"
      "${alsa-plugins}/lib/alsa-lib"
    ];
  };
in
rustPlatform.buildRustPackage {
  pname = "sonora";
  inherit version;

  src = fetchFromGitHub {
    owner = "sonorahq";
    repo = "sonora";
    tag = "v${version}";
    hash = "sha256-6/zLWkUb8BxeLqnXo9X8IK67yKnXBFnDLkqSlmPGLY8=";
  };

  cargoHash = "sha256-X+a327rA8DEGr2aH6w2VbXixKCfmALe8DPy+yTvYalw=";

  cargoBuildFlags = [
    "--package"
    "sonora"
  ];
  doCheck = false;

  nativeBuildInputs = [
    cmake
    pkg-config
    makeWrapper
    installShellFiles
  ];

  buildInputs = [
    dbus
    fontconfig
    libxcb
    libxkbcommon
    libx11
    pipewire
    # nixpkgs' cargo hooks make libsqlite3-sys link the system sqlite
    # instead of the copy rusqlite bundles.
    sqlite
    stdenv.cc.cc.lib
    (alsa-lib-with-plugins.override {
      plugins = [
        alsa-plugins
        pipewire
      ];
    })
  ];

  env.SONORA_SOLOIST_LAUNCHER = soloistLauncher;

  postInstall = ''
    install -Dm444 assets/linux/sonora.desktop "$out/share/applications/sonora.desktop"
    install -Dm444 assets/linux/sonora.svg "$out/share/icons/hicolor/scalable/apps/sonora.svg"
    for icon in assets/linux/icons/hicolor/*/apps/sonora.png; do
      size="$(basename "$(dirname "$(dirname "$icon")")")"
      install -Dm444 "$icon" "$out/share/icons/hicolor/$size/apps/sonora.png"
    done

    LICENSE_DIR="$out/share/licenses/sonora"
    install -Dm444 COPYING "$LICENSE_DIR/LICENSE"
    install -Dm444 docs/THIRD-PARTY.md "$LICENSE_DIR/THIRD-PARTY.md"
    install -Dm444 assets/fonts/LICENSE.txt "$LICENSE_DIR/sonora/LICENSE.Inter"
    for licence in assets/icons/*/LICENSE; do
      pack="$(basename "$(dirname "$licence")")"
      install -Dm444 "$licence" "$LICENSE_DIR/icons/LICENSE.$pack"
    done
    install -Dm444 assets/icons/LICENSE "$LICENSE_DIR/icons/LICENSE"
  ''
  + lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
    installShellCompletion --cmd sonora \
      --bash <("$out/bin/sonora" completions bash) \
      --zsh <("$out/bin/sonora" completions zsh) \
      --fish <("$out/bin/sonora" completions fish)
  '';

  postFixup = ''
    patchelf \
      --set-interpreter "${stdenv.cc.bintools.dynamicLinker}" \
      --add-rpath "${lib.makeLibraryPath (runtimeLibraries ++ [ stdenv.cc.cc.lib ])}" \
      "$out/bin/sonora"
    wrapProgram "$out/bin/sonora" \
      --set ALSA_PLUGIN_DIR ${alsaPluginDirectory} \
      --prefix GIO_EXTRA_MODULES : ${glib-networking}/lib/gio/modules \
      --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : ${gstPluginPath} \
      --prefix XDG_DATA_DIRS : ${gsettingsSchemas}
  '';

  meta = {
    description = "Native, familiar music streaming client";
    homepage = "https://github.com/sonorahq/sonora";
    mainProgram = "sonora";
    license = with lib.licenses; [
      gpl3Plus
      ofl
      isc
    ];
    platforms = lib.platforms.linux;
  };
}
