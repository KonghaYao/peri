#!/usr/bin/env bash
exec mise -C "$(dirname "${BASH_SOURCE[0]}")" run dev:tui -- "$@"
