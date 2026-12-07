# OpenCAD Project Server

The project server stores shared documents and their immutable version history.
The standalone browser companion creates and browses projects, uploads and
downloads files, previews UTF-8 text, and restores old versions without
discarding intervening history. You can give an upload or restore an optional
version name that appears in history. To edit server-hosted DWG files, use
the [project-enabled OpenCAD Studio fork](https://github.com/jgennari/OpenCADStudio/tree/feature/project-hosts)
on desktop or web. Both editor builds need project-server support built in.
The standalone companion is a file browser and does not embed an editor.

## Local setup

Install Rust with Cargo (edition 2024 support) and Git, then run from the repository:

```sh
cargo run --locked
```

The default server listens at `127.0.0.1:8080` and writes to `./data`. Without a
configured token, loopback access does not require sign-in.

| Setting | Default | What it controls |
| --- | --- | --- |
| `PROJECT_SERVER_BIND` | `127.0.0.1:8080` | Listen IP and port |
| `PROJECT_SERVER_DATA_DIR` | `./data` | Persistent, writable project storage |
| `PROJECT_SERVER_TOKEN` | unset | Shared bearer token for API requests |
| `PROJECT_SERVER_ALLOW_PUBLIC` | `false` | Explicitly allows unauthenticated non-loopback binding when set to `true` |
| `PROJECT_SERVER_ALLOWED_ORIGINS` | unset | Comma-separated exact browser origins for cross-origin API access |
| `PROJECT_SERVER_ALLOWED_HOSTS` | unset | Comma-separated exact incoming Host authorities trusted without a bearer token, such as `cad.example.com,cad.example.com:8443` |
| `PROJECT_SERVER_BASE_PATH` | unset | Base path served by the worker when the proxy preserves the prefix |

There are no per-user accounts. A bearer token grants access to the API, so
share it only with trusted users and use HTTPS for remote access. Back up the
data directory to keep projects and version history.

Without a token, the API accepts Host authorities only for `localhost`,
loopback IPs, or explicit entries in the allowed-host or allowed-origin list.
This also applies with `PROJECT_SERVER_ALLOW_PUBLIC=true` and to requests
with no Origin header. For a trusted reverse proxy that preserves a non-loopback
Host, configure that exact authority, including the port if sent. An HTTPS
proxy can also list its public HTTPS origin for same-origin browsers that do
not send Fetch Metadata headers. The server does not trust forwarded host
headers. Do not publish a tokenless listener through a proxy that rewrites
Host to loopback unless the proxy itself restricts access.

## Desktop and browser URLs

| Client | Direct local access | Hosted separately from the editor, with prefix `/cad` |
| --- | --- | --- |
| Project server base in OpenCAD desktop or web | `http://127.0.0.1:8080` | `https://projects.example/cad` |
| OpenCAD web editor origin | Depends on where you run the web editor | `https://editor.example` |
| Browser companion | `http://127.0.0.1:8080/projects/` | `https://projects.example/cad/projects/` |
| API root | `http://127.0.0.1:8080/api/v1` | `https://projects.example/cad/api/v1` |

Enter the same base URL in the desktop connection settings or the browser's
**Server connection** panel. Do not include `/api/v1` or `/projects/` in
that field. The companion defaults to the origin and prefix it was loaded
from. A document link has the form
`/projects/?project=PROJECT_ID&path=parts%2Fbracket.dwg` (prepend the proxy
prefix if used). The link contains no credentials or server override. When
the page and API are on different origins, the recipient must configure the
same API base in their browser tab. The companion retains connection settings
and the optional bearer token for the tab session. Clear the token through
**Server connection** when done.

For a prefix-preserving reverse proxy, set `PROJECT_SERVER_BASE_PATH=/cad`
and forward `/cad/projects/` and `/cad/api/v1/` unchanged. If your proxy
strips `/cad` before forwarding both routes, leave the worker's base path
unset and still enter the public base with `/cad` in the client. Either way,
the proxy should preserve the public `Host`, query strings, authentication and conditional request
headers, `ETag` response headers, and `412` responses.

For the OpenCAD web editor at `https://editor.example` to access
`https://projects.example/cad`, set
`PROJECT_SERVER_ALLOWED_ORIGINS=https://editor.example` on the project
server. Origins have a scheme, host, and port if applicable, but no path.
Add each exact browser origin explicitly. The companion served by the project
worker is same-origin and does not need a separate entry. If you serve the
companion elsewhere, serve the browser files from a `/projects/` path, add
that origin too, and set its connection to the same API base URL.
API CORS must support `OPTIONS` preflights, `GET`, `POST`, and
`PUT`, allow `Authorization`, `Content-Type`, `If-Match`, and
`If-None-Match`, and expose `ETag`. Proxies must let preflights through
without a bearer token. Serve the API over HTTPS when the browser page uses
HTTPS.

## Docker

```sh
docker build -t opencad-project-server .
# Set PROJECT_SERVER_TOKEN in your shell before running the container.
docker run --rm --name opencad-project-server \
  -p 127.0.0.1:8080:8080 \
  -e PROJECT_SERVER_TOKEN \
  -v opencad-project-data:/data \
  opencad-project-server
```

The image binds to all interfaces *inside* the container and runs as UID/GID
`10001`. For a bind mount, make its directory writable by that user. Use
`PROJECT_SERVER_TOKEN` for authenticated access. For an intentionally
unauthenticated container, provide `-e PROJECT_SERVER_ALLOW_PUBLIC=true` in
place of the token and ensure the port is reachable only where intended.

## HTTP API v1

Append `/api/v1` to the server base URL after removing trailing slashes.
The following example assumes the default loopback server and a local
`bracket.dwg` file. If bearer auth is enabled, add
`-H "Authorization: Bearer $PROJECT_SERVER_TOKEN"` to every request.

```sh
api=http://127.0.0.1:8080/api/v1
curl -fsS "$api/projects"
curl -fsS "$api/projects" \
  -H 'Content-Type: application/json' \
  --data-binary '{"name":"Workshop"}'

# Copy the returned project id into this variable.
project_id=REPLACE_WITH_PROJECT_ID
curl -fsS "$api/projects/$project_id/documents"
curl -fsS -X PUT "$api/projects/$project_id/file?path=parts%2Fbracket.dwg&message=Initial%20design" \
  -H 'Content-Type: application/octet-stream' \
  -H 'If-None-Match: *' \
  --data-binary @bracket.dwg
curl -fsS -D - -o downloaded.dwg \
  "$api/projects/$project_id/file?path=parts%2Fbracket.dwg"
curl -fsS "$api/projects/$project_id/history?path=parts%2Fbracket.dwg"
```

Use the quoted `ETag` from the current file response as `If-Match` when
replacing that file. Send the raw bytes in the `PUT` body. Read an older file
by adding `revision=<revision-id>` to the file URL. Restore it by sending
`POST /projects/{id}/restore?path=<path>&revision=<revision-id>` with the
**current** quoted `If-Match` value. Both upload and restore accept an
optional one-line `message` query parameter (up to 200 UTF-8 bytes) to name
the new revision. Omit it to use
the server's default revision message. URL-encode project IDs and query
parameters as appropriate. A successful write returns `{"version":"..."}`
after commit. HTTP `412` means a write precondition failed. Read the current
version and review the changes before retrying.

Uploading identical bytes or restoring already-current bytes still creates
a new revision. History is newest first, up to 1,000 entries per request.
Pass `before=<last-revision-id>` to continue. Each data directory supports up
to 1,024 projects, with up to 2,048 files per project and 32 MiB per file.
Paths are case-sensitive, slash-separated relative paths of up to 512 UTF-8
bytes. Use a local filesystem with file locks and atomic renames. The server
owns its bare repositories. Stop all server processes before running manual
repository maintenance.
