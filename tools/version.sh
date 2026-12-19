#!/usr/bin/env bash
# Prints the version in Cargo.toml.
set -eu
cd "$(dirname "$0")/.."
sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml | head -1
