# Shared settings for the S9 harness — sourced by run.sh and restart.sh.
# A database and package directory of its own under spikes/s9; never selu.db.
export SELU__DATABASE__URL="sqlite://$here/data/spike.db?mode=rwc"
export SELU__INSTALLED_AGENTS_DIR="$here/package"
export SELU__ENCRYPTION_KEY="$(head -c 32 /dev/urandom | base64)"   # throwaway
export SELU__EGRESS_PROXY_ADDR="127.0.0.1:18888"                    # nothing listens; the spike tools make no outbound calls
export RUST_LOG="${RUST_LOG:-selu_orchestrator=info}"
