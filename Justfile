# SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
# SPDX-License-Identifier: MIT

set dotenv-required
set dotenv-load

setup:
    rustup target add x86_64-unknown-linux-musl
    podman buildx inspect --bootstrap

fixup:
    git add .
    git commit --fixup HEAD
    GIT_SEQUENCE_EDITOR=true git rebase -i --autosquash HEAD~2

merge:
    #!/bin/sh
    set -eu
    trap 'git switch dev' EXIT
    git switch main
    git merge dev

merge-squash:
    #!/bin/sh
    set -eu
    git switch main
    trap 'git switch dev' EXIT

    printf 'Commit message: '
    IFS= read -r MSG
    git merge --squash dev
    {
        printf '%s\n\n' "$MSG"
        git log --reverse HEAD..dev --format='- %s%n%n  %b'
    } | git commit -F -

short_sha := `git rev-parse --short HEAD`
target := "x86_64-unknown-linux-musl"
# Build the application in debug or release mode.
build mode="debug":
    #!/bin/sh
    set -eu
    export CARGO_GIT_COMMIT={{ short_sha }}
    case "{{ mode }}" in
        debug)
            cargo build --locked --target {{ target }}
            ;;
        release)
            cargo build --release --locked --target {{ target }}
            ;;
        *)
            echo "Invalid build mode: {{ mode }} (expected debug or release)" >&2
            exit 1
            ;;
    esac

audit:
    cargo audit || true

check:
    cd backend && cargo clippy

test: check audit
    CARGO_GIT_COMMIT={{ short_sha }} cargo test --locked --target {{ target }}

podman-clean:
    podman image prune -f

# Build the matching application first, then its container image.
podman-build mode="debug": (build mode)
    #!/bin/sh
    set -eu
    case "{{ mode }}" in
        debug)
            podman build --tag chhoto-url:debug -f deploy/Containerfile.debug .
            ;;
        release)
            podman build --tag chhoto-url:release --build-arg TARGETARCH=amd64 -f deploy/Containerfile.alpine .
            ;;
        *)
            echo "Invalid build mode: {{ mode }} (expected debug or release)" >&2
            exit 1
            ;;
    esac

podman-stop:
    #!/bin/sh
    set -eu
    ids="$(podman ps -aq --filter 'name=^chhoto-url$')"
    if [ -n "$ids" ]; then
        printf '%s\n' "$ids" | xargs podman stop
        printf '%s\n' "$ids" | xargs podman rm
    fi

# Run a locally built image, or pull and run the development image from GHCR.
podman-run mode="debug": podman-stop
    #!/bin/sh
    set -eu

    set -- -t -p "4567:${CHHOTO_LISTEN_PORT}" --name chhoto-url \
        --cap-drop=ALL --env-file ./.env -v "${DB_DIR}:/data"

    case "{{ mode }}" in
        debug)
            image=chhoto-url:debug
            set -- "$@" -v "./frontend:/app/frontend/base"
            ;;
        release)
            image=chhoto-url:release
            ;;
        github)
            image=ghcr.io/sintan1729/chhoto-url:dev
            podman pull "$image"
            ;;
        *)
            echo "Invalid run mode: {{ mode }} (expected debug, release, or github)" >&2
            exit 1
            ;;
    esac

    podman run "$@" -d "$image"
    podman logs chhoto-url -f

reset-db: podman-stop
    rm -f testing-data/urls.sqlite-shm testing-data/urls.sqlite-wal
    cp testing-data/urls1.sqlite testing-data/urls.sqlite

podman-test mode="debug": test (podman-build mode) (podman-run mode)

upgrade-deps-pre:
    cargo upgrade --verbose
    cargo update --verbose
    git add backend/Cargo.toml Cargo.lock
    git commit -m "chore: Updated deps"

upgrade-deps: upgrade-deps-pre test

conf_tag := `sed -rn 's/^version = "(.+)"$/\1/p' Cargo.toml`
last_tag := `git describe --tags --abbrev=0`
bumped := `git log -1 --pretty=%B | grep "build: Bumped version to " | wc -l`
uncommitted := `git status --porcelain=v1 2>/dev/null | wc -l`

tag:
    #!/bin/sh
    set -eu
    if [ "{{ bumped }}" != 0 ]; then
        [ "{{ uncommitted }}" = 0 ] || exit 1
        if [ "{{ conf_tag }}" != "{{ last_tag }}" ]; then
            git tag "{{ conf_tag }}" -m "Version {{ conf_tag }}"
        fi
    fi

upgrade-version:
    cargo update -p chhoto-url --verbose
    git add Cargo.toml Cargo.lock
    git commit -m "build: Bumped version to {{ conf_tag }}"

clean: podman-stop
    @echo "Cleaning up..."
    cargo clean

minify:
    rm -rf "/tmp/chhoto-url-site/"
    @echo "Minifying resources..."
    minify -rs "./website/" -o "/tmp/chhoto-url-site/"
    find /tmp/chhoto-url-site/ -type f -regextype egrep -not -regex '.+\.(html|js|css|svg|ico|png|webp)' -delete
    @bust_html_assets_cache.py /tmp/chhoto-url-site

deploy: minify
    @echo "Deploying website for public access..."
    rsync -aAXhP --delete "/tmp/chhoto-url-site/" "vps-rsync:/home/admin/podman/chhoto-url/landing/"

purge-cache:
    #!/bin/sh
    set -eu
    token="$(cat "$HOME/.config/cloudflare_cache_purge_token")"
    zone_id="$(curl -fsS \
        "https://api.cloudflare.com/client/v4/zones?name=chhoto.link" \
        -H "Authorization: Bearer $token" \
        | jq -r '.result[0].id')"

    if [ -z "$zone_id" ] || [ "$zone_id" = "null" ]; then
        echo "Failed to find Cloudflare zone for chhoto.link" >&2
        exit 1
    fi

    response="$(curl -fsS \
        -X POST \
        "https://api.cloudflare.com/client/v4/zones/$zone_id/purge_cache" \
        -H "Authorization: Bearer $token" \
        -H "Content-Type: application/json" \
        --data '{"hosts":["chhoto.link"]}')"

    if ! printf '%s\n' "$response" | jq -e '.success == true' >/dev/null; then
        echo "Cloudflare cache purge failed:" >&2
        printf '%s\n' "$response" | jq . >&2
        exit 1
    fi

    echo "Cloudflare cache purged for chhoto.link"

publish: deploy purge-cache
    rm -rf "/tmp/chhoto-url-site/"
    @echo "Done!"
