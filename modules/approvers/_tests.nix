{
  pkgs,
  inputs,
  approvers,
  sshTrust,
  nixosModule,
}:
let
  inherit (pkgs) lib;

  # Stand-in values: unpadded base64url of the right shape, not real keys.
  testWebauthn = {
    credentialId = "AAECAwQFBgcICQoLDA0ODw";
    publicKeyCose = "pQECAyYgASFYIGJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXo";
    algorithm = "ES256";
  };
  testApprover = {
    name = "test-approver";
    description = "Software authenticator of the VM tests";
    webauthn = testWebauthn;
  };
  sshApprover = {
    name = "hsm-yk-usb-c-5-nfc";
    description = "Resident FIDO2 key on YubiKey 5C NFC";
    sshKey = "hsm-yk-usb-c-5-nfc";
  };

  nixos =
    extra:
    (inputs.nixpkgs.lib.nixosSystem {
      modules = [
        inputs.nixpkgs.nixosModules.readOnlyPkgs
        nixosModule
        {
          nixpkgs.pkgs = pkgs;
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "26.05";
        }
        extra
      ];
    }).config;

  enabled = nixos {
    swanLake.approvers = {
      enable = true;
      extraApprovers = [ testApprover ];
    };
  };
  renderedText = enabled.environment.etc."swan-lake/approvers.json".text;

  throws = v: !(builtins.tryEval (builtins.deepSeq v v)).success;
  refused = entries: throws (approvers.mkDocument entries);

  cases = {
    registry-checks = {
      actual = !(throws approvers.entries) && approvers.registry.schemaVersion == 1;
      expected = true;
    };

    document-format = {
      actual = approvers.mkDocument [
        testApprover
        sshApprover
      ];
      expected = {
        schema = "swan-lake-approvers";
        version = 1;
        approvers = [
          {
            name = "hsm-yk-usb-c-5-nfc";
            description = "Resident FIDO2 key on YubiKey 5C NFC";
            sshKey = {
              id = "hsm-yk-usb-c-5-nfc";
              publicKey = sshTrust.keys.hsm-yk-usb-c-5-nfc.publicKey;
            };
          }
          testApprover
        ];
      };
    };

    eddsa-accepted = {
      actual =
        (builtins.head
          (approvers.mkDocument [
            (
              testApprover
              // {
                webauthn = testWebauthn // {
                  algorithm = "EdDSA";
                };
              }
            )
          ]).approvers
        ).webauthn.algorithm;
      expected = "EdDSA";
    };

    module-renders = {
      actual = {
        text = renderedText;
        document = enabled.swanLake.approvers.document;
      };
      expected = {
        text =
          builtins.toJSON (approvers.mkDocument (approvers.registry.approvers ++ [ testApprover ])) + "\n";
        document = approvers.mkDocument (approvers.registry.approvers ++ [ testApprover ]);
      };
    };

    module-disabled-is-inert = {
      actual = (nixos { }).environment.etc ? "swan-lake/approvers.json";
      expected = false;
    };

    module-refuses-bad-extra = {
      actual = throws (
        (nixos {
          swanLake.approvers = {
            enable = true;
            extraApprovers = [
              (
                testApprover
                // {
                  webauthn = testWebauthn // {
                    algorithm = "RS256";
                  };
                }
              )
            ];
          };
        }).environment.etc."swan-lake/approvers.json".text
      );
      expected = true;
    };

    invalid-entries-refused = {
      actual = {
        not-an-attrset = refused [ "test-approver" ];
        unknown-field = refused [ (testApprover // { comment = "x"; }) ];
        no-name = refused [ (removeAttrs testApprover [ "name" ]) ];
        name-with-space = refused [ (testApprover // { name = "test approver"; }) ];
        name-leading-dash = refused [ (testApprover // { name = "-test"; }) ];
        no-description = refused [ (removeAttrs testApprover [ "description" ]) ];
        empty-description = refused [ (testApprover // { description = ""; }) ];
        both-kinds = refused [ (testApprover // { sshKey = "hsm-yk-usb-c-5-nfc"; }) ];
        neither-kind = refused [ (removeAttrs testApprover [ "webauthn" ]) ];
        webauthn-unknown-field = refused [
          (
            testApprover
            // {
              webauthn = testWebauthn // {
                counter = 0;
              };
            }
          )
        ];
        webauthn-missing-field = refused [
          (testApprover // { webauthn = removeAttrs testWebauthn [ "publicKeyCose" ]; })
        ];
        padded-credential-id = refused [
          (
            testApprover
            // {
              webauthn = testWebauthn // {
                credentialId = "AAECAwQFBgcICQoLDA0ODw==";
              };
            }
          )
        ];
        standard-base64-key = refused [
          (
            testApprover
            // {
              webauthn = testWebauthn // {
                publicKeyCose = "pQECAyYgASFYIGJj+GVm/2hp";
              };
            }
          )
        ];
        impossible-length = refused [
          (
            testApprover
            // {
              webauthn = testWebauthn // {
                credentialId = "AAECA";
              };
            }
          )
        ];
        unknown-algorithm = refused [
          (
            testApprover
            // {
              webauthn = testWebauthn // {
                algorithm = "RS256";
              };
            }
          )
        ];
        unknown-ssh-key = refused [ (sshApprover // { sshKey = "no-such-key"; }) ];
        duplicate-name = refused [
          testApprover
          (sshApprover // { name = "test-approver"; })
        ];
        duplicate-credential = refused [
          testApprover
          (testApprover // { name = "other"; })
        ];
      };
      expected = lib.mapAttrs (_: _: true) cases.invalid-entries-refused.actual;
    };
  };

  failures = lib.filterAttrs (_: c: c.actual != c.expected) cases;
  report = lib.concatStringsSep "\n" (
    lib.mapAttrsToList (name: c: ''
      FAIL ${name}
        expected: ${builtins.toJSON c.expected}
        actual:   ${builtins.toJSON c.actual}'') failures
  );
in
{
  approvers =
    pkgs.runCommand "approvers-tests"
      {
        nativeBuildInputs = [ pkgs.jq ];
        passAsFile = [
          "report"
          "rendered"
        ];
        inherit report;
        rendered = renderedText;
      }
      ''
        if [ -s "$reportPath" ]; then
          cat "$reportPath"
          exit 1
        fi
        # The rendered file is one JSON document with the test approver.
        jq -e '.schema == "swan-lake-approvers" and .version == 1
          and ([.approvers[].name] | index("test-approver") != null)' "$renderedPath" >/dev/null
        echo "${toString (builtins.length (builtins.attrNames cases))} approvers cases passed" > $out
      '';
}
