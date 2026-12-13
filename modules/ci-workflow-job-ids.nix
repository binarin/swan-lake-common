# check.yaml (master and dispatch) and pr.yaml (merge requests) run the
# same jobs; they differ only in name, triggers and the checkout ref. Branch
# protection requires checks by job, so a job in one file only would go
# unchecked on master or in merge requests.
{ ... }:
{
  perSystem =
    { pkgs, ... }:
    {
      checks.ci-workflow-job-ids =
        pkgs.runCommand "ci-workflow-job-ids"
          {
            nativeBuildInputs = [ pkgs.yq-go ];
            check = ../.forgejo/workflows/check.yaml;
            pr = ../.forgejo/workflows/pr.yaml;
          }
          ''
            yq '.jobs | keys | .[]' "$check" | sort > check-jobs
            yq '.jobs | keys | .[]' "$pr" | sort > pr-jobs
            if ! diff check-jobs pr-jobs; then
              echo "check.yaml (<) and pr.yaml (>) declare different job ids" >&2
              exit 1
            fi
            cp check-jobs $out
          '';
    };
}
