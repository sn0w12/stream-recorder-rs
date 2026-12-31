# Stream Recorder

A high-performance CLI tool written in Rust for recording live streams from a variety of platforms. It automatically monitors specified accounts or channels, records streams with FFmpeg, generates thumbnails, uploads content to multiple file hosting services, and sends notifications via Discord webhooks.

## Prerequisites

- Rust
- FFmpeg (must be installed and available in PATH)

## Installation

### From cargo

```bash
cargo install stream-recorder
```

### From Source

```bash
git clone https://github.com/sn0w12/stream-recorder-rs.git
cd stream-recorder-rs
cargo build --release
```

## Quick Start

For additional help, run:

```bash
stream-recorder -h
```

1. **Install a platform**

    To begin recording streams, you need to either install or create a platform json file. If you are looking to create your own, read the [docs](./platforms/DOCS.md) or look into `/platforms/*` for examples.

    To install an already existing one, you can use the cli.

    ```bash
    stream-recorder platform install {url}
    ```

    To find existing platforms, you can use the search command.

    ```bash
    stream-recorder platform search
    ```

2. **Save a platform API token** (if required by the platform):

    Using the system credential store (recommended):

    ```bash
    stream-recorder token save-platform PLATFORM_ID YOUR_TOKEN_HERE
    ```

    Or define tokens in a `.env` file at `~/.config/stream-recorder/.env`:

    ```env
    PLATFORM_API_TOKEN=YOUR_TOKEN_HERE
    ```

3. **Configure monitored accounts** (use `platform_id:username` format):

    ```bash
    stream-recorder config add monitors platform1:user1
    stream-recorder config add monitors platform2:user2
    ```

4. **Set output directory (optional):**

    ```bash
    stream-recorder config set output_directory ./my_recordings
    ```

5. **Start monitoring:**
    ```bash
    stream-recorder
    ```

The tool will run continuously, monitoring for live streams and recording them automatically.

## Extensions

Extensions are sandboxed Lua scripts that run at defined points in the recording
pipeline. They can inspect the session, call HTTP endpoints, run processes, and
add values to the notification template.

```bash
stream-recorder extension new <id>
stream-recorder extension install <url>
stream-recorder extension list
stream-recorder extension debug <id> <hook>
```

The `process` permission runs programs as your user, so only install extensions
you trust. See [extensions/DOCS.md](./extensions/DOCS.md) for the manifest,
hooks, Lua API, template values, and security model. Lua type definitions for
the `sr` API and hook context are in
[`extensions/sr.d.lua`](./extensions/sr.d.lua).

## Stream Recording Flow

The diagram below shows the main phases of a recording session and how the major parts of the system interact.

```mermaid
flowchart TD
    A[Start application] --> B[Load config and platforms]
    B --> C[Create monitor tasks]
    C --> D[Poll platform pipelines]

    D --> E{Stream live?}
    E -->|No| F[Sleep]
    F --> D

    E -->|Yes| G[Start recording]
    G --> H[Save stream segment to disk]
    H --> I{Continuation window enabled?}

    I -->|No| J[Post-process recording]
    I -->|Yes| K[Wait for stream continuation]
    K --> L{Stream resumes?}
    L -->|Yes| G
    L -->|No| M[Merge session segments]
    M --> J

    J --> N[Upload to enabled services]
    N --> D

    style A fill:#d9f2ff,stroke:#1f6f8b,color:#111
    style D fill:#fff4d6,stroke:#a36a00,color:#111
    style G fill:#e8f7e8,stroke:#2f7d32,color:#111
    style J fill:#ffe6e6,stroke:#b42318,color:#111
```

## Configuration

Configuration is stored in `~/.config/stream-recorder/config.toml` (Linux/macOS) or `%APPDATA%\stream-recorder\config.toml` (Windows).

The running recorder watches this file for changes. Most settings take effect the next time they are read, and changes to `monitors` automatically start or stop the affected monitor tasks.

### Setting Types

1. Duration
    - A time span used by settings like `step_delay`, `fetch_interval`, and retention windows.
    - Examples: `500ms`, `30s`, `5m`, `1h30m`, `1.5d 2h`

2. FileSize
    - A byte size used by settings like `min_free_space`.
    - Examples: `42`, `10KB`, `5MiB`, `1.5GB`

### Available Settings

#### Monitoring

| Setting                            | Description                                                                                                 | Default |
| ---------------------------------- | ----------------------------------------------------------------------------------------------------------- | ------- |
| `monitors`                         | List of platform_id:username to monitor                                                                     | `none`  |
| `min_stream_duration`              | Minimum recorded duration required before post-processing. Accepts values like 5m, 90s, or 1h.              | `none`  |
| `stream_reconnect_delay`           | How long to wait for a stream continuation before post-processing. Accepts values like 5m, 30s, or 1h.      | `none`  |
| `stream_metadata_refresh_interval` | Refresh extracted stream metadata during active recordings. Accepts values like 30s, 5m, or 1h.             | `none`  |
| `monitor_spawn_delay`              | Delay between spawning each monitor task on startup or config reload. Accepts values like 500ms, 2s, or 5s. | `10s`   |
| `step_delay`                       | Delay between each step in a platform. Accepts values like 500ms, 2s, or 1m.                                | `500ms` |
| `fetch_interval`                   | How often monitors are fetched. Accepts values like 30s, 2m, or 1h.                                         | `2m`    |

#### Video

| Setting         | Description                                                                                                    | Default |
| --------------- | -------------------------------------------------------------------------------------------------------------- | ------- |
| `video_quality` | Quality target for variable bitrate video encoding (lower is better)                                           | `26`    |
| `video_bitrate` | Constant video bitrate for CBR encoding (e.g. 6M, 5000k). When set, uses CBR mode and overrides video_quality. | `none`  |
| `max_bitrate`   | Maximum video bitrate (e.g. 6M, 2500k). When set, adds -maxrate and -bufsize to ffmpeg                         | `none`  |
| `max_fps`       | Maximum framerate a stream will be recorded at.                                                                | `none`  |

#### Post Processing

| Setting             | Description                                                                | Default |
| ------------------- | -------------------------------------------------------------------------- | ------- |
| `title_clean_regex` | Global regular expressions used to clean stream titles for uploader naming | `none`  |

#### Uploads

| Setting              | Description                            | Default |
| -------------------- | -------------------------------------- | ------- |
| `max_upload_retries` | Maximum number of upload retries       | `3`     |
| `disabled_uploaders` | List of uploaders to skip uploading to | `none`  |

#### Thumbnails

| Setting          | Description                                                | Default   |
| ---------------- | ---------------------------------------------------------- | --------- |
| `thumbnail_size` | Size of each thumbnail in the grid, in WIDTHxHEIGHT format | `320x180` |
| `thumbnail_grid` | Grid layout for thumbnails, in COLSxROWS format            | `3x3`     |

#### Notifications

| Setting                            | Description                             | Default |
| ---------------------------------- | --------------------------------------- | ------- |
| `discord_webhook_url`              | Discord webhook URL for notifications   | `none`  |
| `upload_complete_message_template` | Template for upload completion messages | `none`  |

#### Storage

| Setting                          | Description                                                                 | Default        |
| -------------------------------- | --------------------------------------------------------------------------- | -------------- |
| `output_directory`               | Directory to save recordings                                                | `./recordings` |
| `min_free_space`                 | Minimum free disk space before cleanup (e.g. 20GB, 500MB)                   | `20GB`         |
| `retention_max_age`              | Delete recordings older than this age. Accepts values like 7d, 48h, or 14d. | `none`         |
| `retention_keep_latest_per_user` | Keep only this many of the newest recordings per user                       | `none`         |

#### Extensions

| Setting               | Description                   | Default |
| --------------------- | ----------------------------- | ------- |
| `disabled_extensions` | List of extension IDs to skip | `none`  |

### Configuration Commands

```bash
# View all configuration
stream-recorder config get

# Get specific setting
stream-recorder config get output_directory

# Set a configuration value
stream-recorder config set output_directory /path/to/recordings

# Reset a configuration value to default
stream-recorder config reset output_directory

# Get config file path
stream-recorder config get-path

# Print the configuration tables in README/markdown format
stream-recorder config md
```

## CLI Usage

### Global Options

| Option            | Description                                       |
| ----------------- | ------------------------------------------------- |
| `-t`, `--token`   | Platform API token (overrides stored credentials) |
| `-h`, `--help`    | Print help information                            |
| `-V`, `--version` | Print version information                         |

### Commands

#### `upload`

Upload a file to configured hosting services.

```bash
stream-recorder upload file <path> [--uploader <name>...]
stream-recorder upload list
```

**Subcommands:**

| Subcommand | Description                                  |
| ---------- | -------------------------------------------- |
| `file`     | Upload a file to configured hosting services |
| `list`     | List available uploaders                     |

**Upload options:**

| Option                    | Description                                                                           |
| ------------------------- | ------------------------------------------------------------------------------------- |
| `<path>`                  | Path to the file to upload                                                            |
| `-u`, `--uploader <name>` | Only upload to specific services. Can be specified multiple times or comma-separated. |

When `--uploader` is omitted, the tool auto-detects the file type from its extension and uploads only to the matching uploader kind (video uploaders for `.mp4`, `.mkv`, etc.; image uploaders for `.jpg`, `.png`, etc.). If the extension is unknown, it uploads to all configured and ready uploaders.

**Examples:**

```bash
# Upload to all available uploaders (auto-detects video vs image)
stream-recorder upload file recording.mp4

# Upload to specific uploaders
stream-recorder upload file recording.mp4 -u bunkr -u gofile

# Upload to specific uploaders (comma-separated)
stream-recorder upload file recording.mp4 -u bunkr,gofile

# List available uploaders
stream-recorder upload list
```

#### `platform`

Install, search, and manage platform definitions.

```bash
stream-recorder platform install <url>
stream-recorder platform search [<query>]
stream-recorder platform list
stream-recorder platform update [<id>]
stream-recorder platform uninstall <id>
```

#### `tui`

Attach a terminal UI to a running `stream-recorder` process started normally. The recorder serves its live state on a local loopback endpoint, and the UI reconnects automatically if the recorder restarts.

```bash
stream-recorder tui
```

| Key        | Action                                  |
| ---------- | --------------------------------------- |
| `Tab`      | Switch between Status and History       |
| `j` / `k`  | Move selection or scroll history        |
| `g` / `G`  | Jump to first or last row               |
| `1` / `2`  | Open Status or History directly         |
| `q`        | Quit the UI (the recorder keeps running) |

Mouse clicks switch pages from the sidebar and select table rows; the scroll wheel moves the selection in the Status and History pages.

The Status page lists every monitor with its current phase, last check, next scheduled check and active detail. The History page lists recorded events such as monitors starting, streams going live, recordings, continuations, post-processing and errors.

## Features

### Discord Integration

Set up Discord notifications:

1. Create a webhook in your Discord server
2. Set the webhook channel to a **forum** channel. It will not work with a normal text channel.
3. Set the webhook URL:
    ```bash
    stream-recorder config set discord_webhook_url https://discord.com/api/webhooks/YOUR_WEBHOOK_ID/YOUR_WEBHOOK_TOKEN
    ```

The tool will send notifications when:

- Recording starts
- Recording completes
- Startup and monitor/runtime errors that need attention
- Uploads complete _(using your template)_

Each monitor creates its own recording thread, and the recorder also creates a
separate `stream-recorder-errors` thread for general operational errors.

### Template System

Templates are rendered using [Handlebars](https://handlebarsjs.com/), a powerful templating engine. You can use all standard Handlebars features: variables, conditionals, loops, and block helpers. See the [Handlebars documentation](https://handlebarsjs.com/guide/) for syntax and advanced usage.

#### Built-in Helpers

The following helpers are registered and available in all templates:

| Helper  | Description                                                                                  |
| ------- | -------------------------------------------------------------------------------------------- |
| `add`   | Adds two numbers. <br>Usage: `{{add a b}}`                                                   |
| `sub`   | Subtract two numbers. <br>Usage: `{{sub a b}}`                                               |
| `gt`    | Returns true if first number is greater than second. <br>Usage: `{{#if (gt a b)}}...{{/if}}` |
| `lt`    | Returns true if first number is lesser than second. <br>Usage: `{{#if (lt a b)}}...{{/if}}`  |
| `ne`    | Returns true if two values are not equal. <br>Usage: `{{#if (ne a b)}}...{{/if}}`            |
| `eq`    | Returns true if two values are equal. <br>Usage: `{{#if (eq a b)}}...{{/if}}`                |
| `lower` | Converts a string to lowercase. <br>Usage: `{{lower username}}`                              |
| `upper` | Converts a string to uppercase. <br>Usage: `{{upper stream_title}}`                          |

For real-world usage, see the example template: [templates/example.hbr](templates/example.hbr)

#### Template Variables

The following variables are available in the template context:

| Variable              | Type   | Description                                          |
| --------------------- | ------ | ---------------------------------------------------- |
| `date`                | String | Current date (YYYY-MM-DD)                            |
| `username`            | String | Streamer's username                                  |
| `output_path`         | String | Path to recorded video file                          |
| `thumbnail_path`      | String | Path to generated thumbnail                          |
| `stream_title`        | String | Title of the stream                                  |
| `duration`            | String | Duration of the stream                               |
| `file_size`           | String | File size of the stream                              |
| `<uploader>_urls`               | Array            | Array of an uploader's uploaded URLs                                      |
| `<uploader>_urls_len`           | Number           | Length of any array variable (e.g. `bunkr_urls_len`)                      |
| `<uploader>_extra`             | String           | First value of an extra such as `direct`, `thumbnail`, or `file_id`       |
| `<uploader>_extra_values`      | Array            | Every value for that extra across uploaded parts                         |
| `<uploader>_extras`            | Array            | Every extra with `label`, `kind`, `value`, `file`, and `part` fields      |
| `<uploader>_raw_response`      | Object or Array  | Raw response returned by the service, or an array for split uploads       |
| `<uploader>_raw_responses`     | Array            | Raw response for every uploaded part                                      |
| `<uploader>_parts`             | Array            | One object per uploaded part with `file`, `urls`, `extras`, and response  |
| `<uploader>_folder_id`         | String           | Resolved destination folder, album, or list ID                            |

Uploader extras map directly into template variables using their label. For
example, `{{pixeldrain_direct}}` is the direct download URL,
`{{goonbox_thumbnail}}` is the image thumbnail, and `{{goonbox_bbcode}}` is the
BBCode embed string. For split uploads, `<uploader>_<label>` is the first value
and `<uploader>_<label>_values` holds every part's value.

| Service    | Extra labels                                                        |
| ---------- | ------------------------------------------------------------------- |
| Bunkr      | `filename` (text)                                                   |
| GoFile     | `code`, `md5` (text)                                                |
| Fileditch  | `embed` (url), `filename`, `size` (text)                            |
| Filester   | `thumbnail` (url), `slug`, `file_id` (text)                         |
| GoonBox    | `original`, `medium`, `thumbnail`, `direct` (url), `bbcode`, `width`, `height` (text) |
| Pixeldrain | `direct`, `thumbnail` (url), `name`, `size` (text)                  |

Raw response fields depend on the service. For example,
`{{filester_raw_response.file_id}}` uses the raw Filester response. Services
that do not return a response body leave the raw response variables empty.
Array variables also get a matching `_len` variable.

#### Testing Templates

Render a test message with mock data:

```bash
stream-recorder template render
```

### Upload Services

The tool supports uploading to multiple services. Credentials are stored securely and used automatically when available.

Upload, retry, splitting, and folder handling come from the [upio](https://github.com/sn0w12/upio) library.

| Uploader     | Credentials                | Notes                                                                                   |
| ------------ | -------------------------- | --------------------------------------------------------------------------------------- |
| Bunkr        | Token                      | Resolves or creates an album named after the streamer.                                  |
| GoFile       | Token (optional)           | Anonymous uploads work; a token raises the limit and enables folders.                   |
| Fileditch    | Token (optional)           | Anonymous uploads work; a token lists uploads in your account.                          |
| Filester     | Token (optional)           | Public file hosting; a token enables folder resolution.                                 |
| Pixeldrain   | API key                    | Required. Create one at <https://pixeldrain.com/user/api_keys>. Folders are lists.       |
| GoonBox      | Username and password      | Image host. Logs in on demand and solves a Cloudflare challenge with a real Chrome.      |

Store credentials with the `token` command:

```bash
stream-recorder token save-bunkr <token>
stream-recorder token save-fileditch <token>
stream-recorder token save-pixeldrain <api-key>
stream-recorder token save-goonbox <username> <password>
```

The recording is uploaded to every service that accepts video, and the thumbnail to every service that accepts only images. GoonBox is the only image-only service, so it receives the thumbnail.

GoonBox needs a Chrome install for its Cloudflare challenge. On a headless Linux server, install Xvfb (`apt install xvfb`); the recorder starts it when `DISPLAY` is unset.

### File Organization

Recordings are organized as follows:

```
output_directory/
├── username1/
│   ├── username1_2025-01-01_12-00-00.mp4
│   ├── username1_2025-01-01_12-00-00_thumb.jpg
│   └── ...
└── username2/
    └── ...
```

### Disk Space Management

The tool automatically manages disk space by:

- Removing recordings older than `retention_max_age`
- Keeping only the newest `retention_keep_latest_per_user` recordings per user
- Monitoring free space in the output directory
- Deleting oldest recordings when space falls below `min_free_space_gb`
- Removing associated thumbnail files
