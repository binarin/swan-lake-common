{ inputs, self, ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      inherit (pkgs) lib;
      home =
        modules:
        (inputs.home-manager.lib.homeManagerConfiguration {
          inherit pkgs;
          modules = [
            self.homeModules.remote-session-launchers
            {
              home.username = "tester";
              home.homeDirectory = "/home/tester";
              home.stateVersion = "26.05";
            }
          ]
          ++ modules;
        }).config;

      fakeScript = name: ''
        { echo '#!${pkgs.python3}/bin/python3 -I'; cat ${./fakes.py}; } > $out/bin/${name}
        chmod +x $out/bin/${name}
      '';
      fake =
        names:
        pkgs.runCommand "fake-${lib.head names}" { } ''
          mkdir -p $out/bin
          ${lib.concatMapStrings fakeScript names}
        '';
      fakes = {
        openssh = fake [ "ssh" ];
        foot = fake [ "foot" ];
        niri = fake [ "niri" ];
        uwsm = fake [ "uwsm" ];
        inherit (pkgs) jq;
      };
      remote = fake [
        "tmux"
        "herdr"
        "nix"
        "prog"
      ];
      ssh = "${fakes.openssh}/bin/ssh";
      foot = "${fakes.foot}/bin/foot";

      nasty = [
        "a b"
        "it's"
        ''say "hi"''
        "$HOME"
        "$(echo injected)"
        "`echo injected`"
        "a;b"
        "*"
        "back\\slash"
        "two\\\\back"
        "\\'"
        "'"
        ""
        "-leading"
      ];
      defaultFlake = "github:binarin/swan-lake-common/swan-lake-current";

      launchers =
        settings:
        let
          config = home [
            {
              programs.remoteSessionLaunchers = {
                enable = true;
                packages = fakes;
              }
              // settings;
            }
          ];
        in
        id:
        "${config.home.activationPackage}/home-files/.local/share/applications/remote-session-${id}.desktop";

      item = protocol: host: remote: {
        inherit protocol host remote;
        name = host;
      };

      chain = launchers {
        tags.t = {
          background = "102030";
          titlePrefix = "[T] ";
        };
        items = {
          ssh-exec = item "ssh" "user@exec.example.com" { exec = [ "prog" ] ++ nasty; } // {
            protocolArgs = [
              "-p"
              "2222"
              "-o"
              "SendEnv=X"
            ];
            tag = "t";
          };
          ssh-nix = item "ssh" "nix.example.com" {
            nixRun = {
              package = "pkg";
              args = nasty;
            };
          };
          ssh-nix-flake = item "ssh" "nix.example.com" {
            nixRun = {
              package = "pkg";
              flake = "github:example/f/b";
            };
          };
          ssh-tmux = item "ssh" "tmux.example.com" { tmux.session = "my session"; };
          ssh-herdr = item "ssh" "herdr.example.com" { herdr = { }; };
          ssh-shell = item "ssh" "shell.example.com" { shell = { }; };
          ssh-tmux-attached = item "ssh" "tmux.example.com" {
            tmux = {
              session = "s'1";
              detachOthers = false;
            };
          };
        };
      };

      allShells = [
        "sh"
        "dash"
        "zsh"
      ];
      footPrefix = title: [
        "foot"
        "--title"
        title
        "-o"
        "main.locked-title=yes"
      ];
      sshCase = id: host: remoteArgv: {
        name = id;
        desktop = chain id;
        shells = allShells;
        expect = [
          {
            prefix = footPrefix id ++ [
              "-e"
              ssh
              "-t"
              "--"
              host
            ];
          }
          {
            prefix = [
              "ssh"
              host
            ];
          }
          { exact = remoteArgv; }
        ];
      };

      chainCases = [
        {
          name = "ssh-exec";
          desktop = chain "ssh-exec";
          shells = allShells;
          expect = [
            {
              prefix = footPrefix "[T] ssh-exec" ++ [
                "-o"
                "colors-dark.background=102030"
                "-e"
                ssh
                "-t"
                "-p"
                "2222"
                "-o"
                "SendEnv=X"
                "--"
                "user@exec.example.com"
              ];
            }
            {
              prefix = [
                "ssh"
                "user@exec.example.com"
              ];
            }
            { exact = [ "prog" ] ++ nasty; }
          ];
        }
        (sshCase "ssh-nix" "nix.example.com" (
          [
            "nix"
            "run"
            "${defaultFlake}#pkg"
            "--"
          ]
          ++ nasty
        ))
        (sshCase "ssh-nix-flake" "nix.example.com" [
          "nix"
          "run"
          "github:example/f/b#pkg"
          "--"
        ])
        (sshCase "ssh-tmux" "tmux.example.com" [
          "tmux"
          "-u"
          "new-session"
          "-A"
          "-D"
          "-s"
          "my session"
        ])
        (sshCase "ssh-herdr" "herdr.example.com" [ "herdr" ])
        {
          name = "ssh-shell";
          desktop = chain "ssh-shell";
          expect = [
            {
              exact = footPrefix "ssh-shell" ++ [
                "-e"
                ssh
                "-t"
                "--"
                "shell.example.com"
              ];
            }
            {
              exact = [
                "ssh"
                "shell.example.com"
              ];
            }
          ];
        }
        (sshCase "ssh-tmux-attached" "tmux.example.com" [
          "tmux"
          "-u"
          "new-session"
          "-A"
          "-s"
          "s'1"
        ])
      ];

      # Focus helper and uwsm handling, with niri windows titled near-misses.
      focusItems = {
        t = item "ssh" "t.example.com" { shell = { }; } // {
          title = "T";
        };
        q = item "ssh" "q.example.com" { shell = { }; } // {
          title = ''say "hi"'';
        };
        sub = item "ssh" "sub.example.com" { shell = { }; } // {
          title = "T-oth";
        };
      };
      windows = builtins.toJSON [
        {
          id = 1;
          title = "T-other";
        }
        {
          id = 2;
          title = "T";
        }
        {
          id = 3;
          title = ''say "hi"'';
        }
        {
          id = 4;
          title = "xT";
        }
      ];
      plain = launchers { items = focusItems; };
      uwsm = launchers {
        items = focusItems;
        uwsm.enable = true;
      };
      customMarker = launchers {
        items = focusItems;
        uwsm.enable = true;
        uwsm.wrappedMarker = "MY_MARK";
      };
      focused = id: {
        exact = [
          "niri"
          "msg"
          "action"
          "focus-window"
          "--id"
          id
        ];
      };
      started = title: host: [
        {
          exact = footPrefix title ++ [
            "-e"
            ssh
            "-t"
            "--"
            host
          ];
        }
        {
          exact = [
            "ssh"
            host
          ];
        }
      ];
      viaUwsm = {
        exact = [
          "uwsm"
          "app"
          "-a"
          "remote-session-t"
          "--"
          foot
        ]
        ++ lib.drop 1 (lib.head (started "T" "t.example.com")).exact;
      };
      focusCase = name: desktop: env: expect: {
        inherit
          name
          desktop
          env
          expect
          ;
      };

      focusCases = [
        (focusCase "focus-exact" (plain "t") { FAKE_NIRI_WINDOWS = windows; } [ (focused "2") ])
        (focusCase "focus-quote" (plain "q") { FAKE_NIRI_WINDOWS = windows; } [ (focused "3") ])
        (focusCase "focus-no-substring" (plain "sub") { FAKE_NIRI_WINDOWS = windows; } (
          started "T-oth" "sub.example.com"
        ))
        (focusCase "niri-not-running" (plain "t") { } (started "T" "t.example.com"))
        (focusCase "focus-fails" (plain "t") {
          FAKE_NIRI_WINDOWS = windows;
          FAKE_NIRI_FOCUS_STATUS = "1";
        } ([ (focused "2") ] ++ started "T" "t.example.com"))
        (focusCase "uwsm-off-never-uwsm" (plain "t") { } (started "T" "t.example.com"))
        (focusCase "uwsm-focus-first" (uwsm "t") { FAKE_NIRI_WINDOWS = windows; } [ (focused "2") ])
        (focusCase "uwsm-marker-unset" (uwsm "t") { } ([ viaUwsm ] ++ started "T" "t.example.com"))
        (focusCase "uwsm-marker-set" (uwsm "t") { _UWSM_WRAPPED = "1"; } (started "T" "t.example.com"))
        (focusCase "uwsm-marker-empty" (uwsm "t") { _UWSM_WRAPPED = ""; } (started "T" "t.example.com"))
        (focusCase "uwsm-custom-marker-unset" (customMarker "t") { _UWSM_WRAPPED = "1"; } (
          [ viaUwsm ] ++ started "T" "t.example.com"
        ))
        (focusCase "uwsm-custom-marker-set" (customMarker "t") { MY_MARK = "1"; } (
          started "T" "t.example.com"
        ))
      ];

      spec = {
        cases = chainCases ++ focusCases;
        path = lib.makeBinPath [ pkgs.coreutils ];
        remotePath = lib.makeBinPath [
          remote
          pkgs.coreutils
          pkgs.bash
        ];
        shells = {
          sh = "${pkgs.bash}/bin/sh";
          dash = "${pkgs.dash}/bin/dash";
          zsh = "${pkgs.zsh}/bin/zsh";
        };
      };
    in
    {
      ciMatrixSystems = [ "test-remote-session-launchers-chain" ];
      tests.remote-session-launchers-chain =
        pkgs.runCommand "remote-session-launchers-chain"
          {
            nativeBuildInputs = [ pkgs.python3 ];
            spec = builtins.toJSON spec;
            passAsFile = [ "spec" ];
          }
          ''
            python3 -I ${./chain.py} "$specPath"
            touch $out
          '';
    };
}
