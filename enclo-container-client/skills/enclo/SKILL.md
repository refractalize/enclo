---
name: enclo
description: Access external authenticated resources through Enclo-provided credentials and its authentication proxy. Use for private GitHub repositories, authenticated GitHub API requests, AWS CLI/SDK access, and other services requiring host-managed credentials, including authentication failures on those resources. Public GitHub clones and downloads that need no credentials can run directly.
---

# Authenticated resources through Enclo

This environment uses Enclo to access credentials managed on the host. Use the
installed client at `$HOME/.local/bin/enclo`; its commands and available services
depend on the host's configured policy. Installing this skill does not grant
access to additional resources.

The client discovers active service settings automatically. Enclo sessions select
their connection through `ENCLO_CONNECTION`. If multiple connections are active
and none is selected, use `enclo --connection NAME ...` with the intended
connection. Do not guess a different account or connection to bypass a denial.

## Private GitHub and authenticated HTTP

Use HTTPS through the Enclo proxy when accessing private repositories or APIs
requiring authentication. The host must configure authentication rules for the
destination. For example:

```sh
enclo proxy -- git clone https://github.com/OWNER/PRIVATE-REPO.git
enclo proxy -- curl --fail https://api.github.com/repos/OWNER/PRIVATE-REPO
```

The proxy injects configured authentication and the client loads the appropriate
CA settings. HTTPS proxying does not authenticate SSH Git URLs. Use an HTTPS URL
for this workflow. Public repositories and public downloads normally need no
Enclo wrapper; a GitHub 404 can also mean a private resource is unauthenticated.

Do not fetch or print a token when proxy authentication suffices. Do not disable
TLS verification or print `enclo proxy --env` output into agent logs: it includes
proxy credentials. If a tool requires a token environment variable and the host
allows that secret, use a scoped child process, for example:

```sh
enclo run GH_TOKEN -- gh repo view OWNER/PRIVATE-REPO
```

Secret names and proxy rules are policy-defined; this example does not imply that
`GH_TOKEN` is enabled on every host.

## AWS

Use Enclo-backed credentials for AWS account access, including read-only API
calls. HTTP proxy wrapping alone does not provide AWS request signing credentials.
Prefer an existing AWS profile whose `credential_process` invokes Enclo. If one
needs configuring, preserve other profiles and use the selected host credential
profile and the actual absolute client path:

```ini
[profile project]
credential_process = /home/USER/.local/bin/enclo --connection CONNECTION aws-credentials HOST_PROFILE
```

Replace `USER`, `CONNECTION`, and `HOST_PROFILE` with the actual values; the local
AWS profile name can differ from the host credential profile. Then run commands
with that profile, for example `aws --profile project sts get-caller-identity`.
AWS SDKs supporting `credential_process` can use the same profile. Do not execute
`aws-credentials` directly into conversation output: it prints credential JSON
for the SDK to consume. Do not persist the returned access keys in files.

## Missing services or denied access

Use `enclo --help` and subcommand help for syntax. If services are unavailable,
report that the host needs `enclo connections start CONNECTION` (or a restart/reload
of its configured services). The client inside this environment cannot start
the host supervisor. If a credential profile, secret, or proxy rule is missing
or denied, report the specific requirement so the host configuration can be
updated; do not search unrelated credential files or repeatedly retry a denial.
