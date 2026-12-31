<!-- SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com> -->
<!-- SPDX-License-Identifier: MIT -->

## Official CLI App

There's an official CLI app for Linux. It's maintained by me, even though I cannot promise to provide proper support. Take a look at it
[here](https://github.com/SinTan1729/chhoto-url-cli). The instructions below describe how to use all the features using `curl`.

## Instructions for CLI usage

The application can be used from the terminal using something like `curl`. In all the examples
below, replace `http://localhost:4567` with where your instance of `chhoto-url` is accessible.

You can get the version of `chhoto-url` the server is running using `curl http://localhost:4567/api/version` and
get the siteurl using `curl http://localhost:4567/api/siteurl`. These routes are accessible without any authentication.

### API key validation

**This is required for programs that rely on a JSON response from Chhoto URL.**

In order to use API key validation, set the [`CHHOTO_API_KEY`](./INSTALLATION.md#chhoto_api_key) environment variable. If this is not set,
the API will default to cookie validation (see section above). If the API key is insecure, a warning will be outputted along with a generated
API key which may be used.

**All responses for requests using API key are JSON encoded.**

Example Linux command for generating a secure API key: `tr -dc A-Za-z0-9 < /dev/urandom | head -c 128`

For each response, the response code will be `200`, `401`, `400`, `403`, `404`, or `500`, depending on the context. The routes are as follows.

## Note

Some of the requests/responses use `shorturl` and `longurl`, while some use `shortlink` and `longlink`. This is due to my own lack of
foresight while developing the initial API. I don't want to change it since it might break compatibility, and the issue isn't big enough to
make that worth it. So please be careful if you use the API.

#### `POST /api/new`

To add a link:

```bash
curl -X POST \
    -H "X-API-Key: <YOUR_API_KEY>" \
    -d '{ \
        "shortlink":"<shortlink>", \
        "longlink":"<longlink>", \
        "expiry_delay": <expiry_delay>, \
        "notes": "<notes>" \
        }' \
    http://localhost:4567/api/new
```

If `<shortlink>` is empty or omitted, one will be generated automatically.
The `<expiry_delay>` is specified in seconds. It is capped to a maximum of 5 years. A missing `<expiry_delay>` or a value of 0 will disable
expiry.

The server will reply in the following format.

```json
{
    "success": true,
    "error": false,
    "shorturl": "<shortlink>",
    "expiry_time": <expiry_time>
}
```

or

```json
{
  "success": false,
  "error": true,
  "reason": "<reason>"
}
```

Multiple links can be created in a single request by sending an array of objects like the example below.

```bash
curl -X POST \
    -H "X-API-Key: <YOUR_API_KEY>" \
    -d '[ \
            { \
                "shortlink":"<shortlink1>", \
                "longlink":"<longlink1>", \
                "expiry_delay": <expiry_delay1>, \
                "notes": "<notes1>" \
            }' \
        ,
            { \
                "shortlink":"<shortlink2>", \
                "longlink":"<longlink2>", \
                "expiry_delay": <expiry_delay2>, \
                "notes": "<notes2>" \
          }' \
        ...
        ...
        ] \
    http://localhost:4567/api/new
```

In that case, the response is an array containing one result per input object (in order), each in one of the formats shown above.
A maximum of 2000 links can be added in a single request. Batch inserts are only available with requests made using a valid API key.

Except for malformed requests or internal server errors, the HTTP status code is always `200`. Clients must inspect the `success` field of
each response object to determine whether the operation succeeded.

#### `GET /api/getconfig`

To get the config for the backend:

```bash
curl -H "X-API-Key: <YOUR_API_KEY>" \
-d '<shortlink>' http://localhost:4567/api/getconfig
```

(This would work without authentication in public mode.)  
The server will reply in the following format.

```json
{
    "version": "<version>",
    "site_url": "<site_url>",
    "allow_capital_letters": true/false,
    "public_mode": true/false,
    "public_mode_expiry_delay": "<delay>",
    "slug_style": "<style>",
    "slug_length": "<len>",
    "try_longer_slug": true/false
}
```

```json
{
  "success": false,
  "error": true,
  "reason": "<reason>"
}
```

#### `GET /api/whoami`

To get the current user role:

```bash
curl -H "X-API-Key: <YOUR_API_KEY>" http://localhost:4567/api/whoami
```

By default, the server will reply with `text/plain`; `admin` if admin access is granted, `public` if admin access is not granted but
public mode is enabled, and `nobody` if no access is granted.

If the header `Accept: application/json` is passed, the response will look like the following.

```json
{
   "admin": true/false,
   "permissions": {
      "create": true/false,
      "read": true/false,
      "list": true/false,
      "config": true/false,
      "edit": true/false,
      "batch": true/false,
      "delete": true/false,
   },
   "public_mode_enabled": true/false,
   "password_enabled": true/false,
   "oidc_enabled": true/false
}

```

#### `PUT /api/edit`

To edit an existing short link:

```bash
curl -X PUT \
-H "X-API-Key: <YOUR_API_KEY>" \
-d '{ \
    "shortlink":"<shortlink>", \
    "longlink":"<longlink>", \
    "reset_hits": <bool>, \
    "expiry_time": <time>, \
    "enabled": <bool>, \
    "notes": <notes> \
    }' \
http://localhost:4567/api/edit
```

Only `shortlink` is mandatory. The existing values will be kept in the database if nothing else is provided.

The server will reply in the following format.

```json
{
    "success": true/false,
    "error": false/true,
    "reason": "<reason"
}
```

#### `QUERY /api/expand`

To get information about a single short link:

```bash
curl -X QUERY -H "X-API-Key: <YOUR_API_KEY>" \
-d '<shortlink>' http://localhost:4567/api/expand
```

The server will reply in the following format.

```json
{
    "success": true,
    "error": false,
    "longurl": "<longurl>",
    "hits": "<hits>",
    "expiry_time": <expiry_time>,
    "notes": "<notes>"
}
```

Or,

```json
{
  "success": false,
  "error": true,
  "reason": "<reason>"
}
```

(This route is not accessible using cookie validation.)

#### `GET /api/all?{params}`

To get a list of all the currently available links:

```bash
curl -H "X-API-Key: <YOUR_API_KEY>" http://localhost:4567/api/all
```

Supported query parameters are as follows.

1. `page_after`: An offset where to start pagination after. It should be a valid shortlink, or an empty response will be received.
   This is faster, and the preferred way of doing pagination.
1. `page_size`: The size of a returned page in number of shortlinks. Default value is 10.
1. `page_no`: Alternative way of doing pagination. This is slower, and should be used only when using `page_after` isn't viable.
1. `filter`: For filtering links. The filter is applied on `shorturl`, `longurl`, and `notes` fields. Must be ASCII, and at least 3
   characters long. Only alphanumeric characters are used for the filtering. Everything else is treated as a separator.

None of the parameters are required. In absence of all of those, all shortlinks are returned. The entries should be positive integers.
If only `page_size` is provided, the first page is returned.

A successful reply would be an array and look like the following.

```json
[
    ...
  {
    "shortlink": "<shortlink>",
    "longlink": "<longlink>",
    "hits": <hits>,
    "expiry_time": <expiry_time>,
    "notes": "<notes>"
  },
    ...
]
```

#### `DELETE /api/del/{shortlink}`

To delete a link:

```bash
curl -X DELETE -H "X-API-Key: <YOUR_API_KEY>" http://localhost:4567/api/del/<shortlink>
```

Where `<shortlink>` is name of the shortened link you would like to delete. For example, if the shortened link is
`http://localhost:4567/example`, `<shortlink>` would be `example`.

The server will output when the instance is accessed over API, when an incorrect API key is received, etc.

### Cookie validation `POST /api/login`

If you have set up a password, first do the following to get an authentication cookie and store it in a file.

```bash
curl -X POST -H "Content-Type: application/json" -d '{"password":"<your-password>","remember": true}' \
-c cookie.txt http://localhost:4567/api/login
```

Or,

```bash
curl -X POST -d "<your-password>" -c cookie.txt http://localhost:4567/api/login
```

You should receive "Correct password!" if the provided password was correct. This will be remembered for 7 days.

For a temporary login session (15 minutes), use the following.

```bash
curl -X POST -H "Content-Type: application/json" -d '{"password":"<your-password>","remember": false}' \
-c cookie.txt http://localhost:4567/api/login
```

For any subsequent request, please add `-b cookie.txt` to provide authentication. Unless specified, all API methods should work
with cookies.

### OIDC validation `GET /api/oidc`

If you have OIDC set up, going to this path will initiate OIDC login. This is only meant for interactive browser usage.
It might be possible to use it from CLI using some tooling, but no support will be provided.

## Permissions

When using granular API keys, the following permissions are needed for each route.

| API route        | Permission                               |
| ---------------- | ---------------------------------------- |
| `/api/new`       | `create`, also `batch` for batch inserts |
| `/api/getconfig` | `config`                                 |
| `/api/whoami`    | `n/a`                                    |
| `/api/all`       | `list`                                   |
| `/api/edit`      | `edit`                                   |
| `/api/expand`    | `read`                                   |
| `/api/del`       | `delete`                                 |

Master API keys, logged in sessions, and granular API keys with `all` permission have full access to all API routes.

## Disable authentication

If you do not define neither a password, nor an OIDC authentication endpoint when starting the docker
image, authentication will be disabled.

This if not recommended in real-world usage, as it will allow anyone to create new links and delete
old ones. This might not seem like a bad idea, until you have hundreds of links pointing to illegal content.
Since there are no logs, it's impossible to prove that those links aren't created by you.

## Healthcheck `GET /api/healthz`

There's a special unauthenticated healthcheck route listening to `127.0.0.1:1729/healthz` (so not accessible by the public).
The port can be changed using [`CHHOTO_HEALTH_PORT`](./INSTALLATION.md/#chhoto_health_port).
When accessed, it would either return `healthy` or `unhealthy`. Look at the [deployment examples](../deploy) to see
how to use it for healthchecks.
