# Gateway RPC surface gap (hermes v0.23.6+4251 vs ulnclaw)

Generated: 2026-12-08. Method: hermes web_routers route inventory
minus routes registered in src/gateway/mod.rs; desktop-refined via
desktop-electron renderer/electron non-test references.

Totals: hermes 280 routes / ulnclaw 296 registered / 193 missing (path-exact).
Of the missing, desktop references 89; minus browser/Webapp-only
(relay/ui-preferences/webapp-*) => ~83 to port for desktop parity.

## Port status (2026-12-09, commits 60dafdf..e763345 on ulnclaw-mobile)

Ported in p1-rpc-port batches 1-8 + final sweep (~70 routes, all tested,
full suite 2818/2818 green):

- audio (3/3): voice-config, stt-lease, tts-lease — `voice_config.rs`
- chat (3/3): file-upload, image-upload, workspaces — `chat_uploads.rs`
- delegation (4/4): routing, backend, model_map, profile_routes — `delegation_routes.rs`
- gateway-connections (6/6): list/save/delete/primary/test/launch-mode/last-used — `gateway_connections.rs`
- git-review (11): list/diff/commit-context/rev-parse/ship-info/stage/unstage/revert/commit/push + gh-auth — `git_review.rs`
- local-models (8): status/hardware/catalog/download/job/delete/activate — `local_models.rs` (embedded catalog + estimator)
- profiles (8): active RW, soul, description, model, describe-auto, setup-command, open-terminal — `profile_routes.rs`
- messaging onboarding (8): telegram pairing full relay flow; whatsapp honest-unsupported (no baileys runtime) — `messaging_onboarding.rs`
- ops (1): POST /api/gateway/start
- sweep (7): fs rename/stat, skills content GET/PUT + lock, mcp servers :name/tools, cron jobs :id/cancel — `final_sweep.rs`

Deliberately NOT ported (not desktop-referenced, or needs infra this
build lacks): providers oauth/custom-endpoints (8), files ticket/stream
(under /api/fs instead), mcp oauth flows, cloud agents/machines,
desktop-plugins, pty, media proxy, linear, host-terminal, display ws,
cron fire webhook (chronos JWT), memory provider setup.

## Missing by feature area (count, route)

### local-models
- /api/local-models/activate
- /api/local-models/catalog
- /api/local-models/download
- /api/local-models/download-browsed
- /api/local-models/download/pause
- /api/local-models/download/resume
- /api/local-models/eject
- /api/local-models/hardware
- /api/local-models/jobs
- /api/local-models/jobs/{job_id}
- /api/local-models/models/{model_id}
- /api/local-models/quickstart
- /api/local-models/runtime/install
- /api/local-models/search
- /api/local-models/search/files
- /api/local-models/server
- /api/local-models/sideload
- /api/local-models/status

### git
- /api/git/base-branches
- /api/git/gh-auth
- /api/git/github-pr
- /api/git/review/commit
- /api/git/review/commit-context
- /api/git/review/create-pr
- /api/git/review/diff
- /api/git/review/list
- /api/git/review/pr-list
- /api/git/review/push
- /api/git/review/rev-parse
- /api/git/review/revert
- /api/git/review/ship-info
- /api/git/review/stage
- /api/git/review/unstage

### profiles
- /api/profiles/import
- /api/profiles/{name}
- /api/profiles/{name}/describe-auto
- /api/profiles/{name}/description
- /api/profiles/{name}/desktop-overlay
- /api/profiles/{name}/export
- /api/profiles/{name}/export/download
- /api/profiles/{name}/model
- /api/profiles/{name}/open-terminal
- /api/profiles/{name}/setup-command
- /api/profiles/{name}/soul

### messaging
- /api/messaging/catalog/{name}/install
- /api/messaging/platforms/signature
- /api/messaging/platforms/{platform_id}
- /api/messaging/platforms/{platform_id}/test
- /api/messaging/telegram/onboarding/start
- /api/messaging/telegram/onboarding/{pairing_id}
- /api/messaging/telegram/onboarding/{pairing_id}/apply
- /api/messaging/whatsapp/onboarding/start
- /api/messaging/whatsapp/onboarding/{pairing_id}
- /api/messaging/whatsapp/onboarding/{pairing_id}/apply

### gateway-connections
- /api/gateway-connections
- /api/gateway-connections/last-used
- /api/gateway-connections/launch-mode
- /api/gateway-connections/{connection_id}
- /api/gateway-connections/{connection_id}/oauth
- /api/gateway-connections/{connection_id}/oauth/complete
- /api/gateway-connections/{connection_id}/oauth/start
- /api/gateway-connections/{connection_id}/primary
- /api/gateway-connections/{connection_id}/ssh
- /api/gateway-connections/{connection_id}/test

### ops
- /api/ops/backup/chunk
- /api/ops/backup/download
- /api/ops/checkpoints
- /api/ops/checkpoints/prune
- /api/ops/config-migrate
- /api/ops/import
- /api/ops/import-upload
- /api/ops/transfer/chunk
- /api/ops/transfer/restore

### providers
- /api/providers/custom-endpoints/{endpoint_id}
- /api/providers/custom-endpoints/{endpoint_id}/activate
- /api/providers/oauth/nous/handoff
- /api/providers/oauth/sessions/{session_id}
- /api/providers/oauth/{provider_id}
- /api/providers/oauth/{provider_id}/poll/{session_id}
- /api/providers/oauth/{provider_id}/start
- /api/providers/oauth/{provider_id}/submit

### files
- /api/files
- /api/files/download
- /api/files/mkdir
- /api/files/read
- /api/files/stream
- /api/files/ticket
- /api/files/upload
- /api/files/upload-stream

### mcp
- /api/mcp/oauth/callback/{server_name:path}
- /api/mcp/oauth/flows/{flow_id}
- /api/mcp/servers/{name:path}/auth
- /api/mcp/servers/{name}
- /api/mcp/servers/{name}/enabled
- /api/mcp/servers/{name}/test
- /api/mcp/servers/{name}/tools

### cron
- /api/cron/fire
- /api/cron/jobs/{job_id}
- /api/cron/jobs/{job_id}/cancel
- /api/cron/jobs/{job_id}/pause
- /api/cron/jobs/{job_id}/resume
- /api/cron/jobs/{job_id}/runs
- /api/cron/jobs/{job_id}/trigger

### cloud
- /api/cloud/agents
- /api/cloud/agents/{agent_id}/connect
- /api/cloud/agents/{agent_id}/start
- /api/cloud/agents/{agent_id}/token
- /api/cloud/machines
- /api/cloud/machines/refresh

### audio
- /api/audio/stt-lease
- /api/audio/transcribe-stream
- /api/audio/tts-lease
- /api/audio/voice-config
- /api/audio/voice-live/session
- /api/audio/voice-live/status

### desktop-plugins
- /api/desktop-plugins/list
- /api/desktop-plugins/read
- /api/desktop-plugins/reconcile
- /api/desktop-plugins/root

### delegation
- /api/delegation/backend
- /api/delegation/backends/model_map
- /api/delegation/backends/profile_routes
- /api/delegation/routing

### webhooks
- /api/webhooks
- /api/webhooks/{name}
- /api/webhooks/{name}/enabled

### memory
- /api/memory/provider
- /api/memory/providers/{name}/config
- /api/memory/providers/{name}/setup

### chat
- /api/chat/file-upload
- /api/chat/image-upload
- /api/chat/workspaces

### skills
- /api/skills/content
- /api/skills/lock

### fs
- /api/fs/rename
- /api/fs/stat

### pty
- /api/pty

### media
- /api/media/proxy

### linear
- /api/linear/issue

### host-terminal
- /api/host-terminal

### display
- /api/display/ws
