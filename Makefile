# What `cli` compiles: `debug` links in seconds; a published binary is `release`.
VARIANT ?= debug

# xoadev/xoa-base at the commit the workflows call, which Dependabot moves: make reads it from them,
# fetches it into .xoa-base/ when it is missing or at another commit, and git checks it.
XOA_BASE := $(sort $(shell sed -n 's|.*xoadev/xoa-base/\.github/[^@]*@\([0-9a-f]\{40\}\).*|\1|p' .github/workflows/*.y*ml))
$(if $(XOA_BASE),,$(error no workflow calls xoa-base yet: add the one its README shows first))
$(if $(filter 1,$(words $(XOA_BASE))),,$(error the workflows call xoa-base at $(XOA_BASE): one commit, in every uses: line))
SHELL_FILES := $(wildcard tools/*.sh)
# CLAUDE.md is one import line.
MD_OPTIONS := --config 'per-file-ignores = { "CLAUDE.md" = ["MD041"] }'
include .xoa-base/$(XOA_BASE)/base.mk
include $(foreach linter,markdown yaml shell actions typos editorconfig rust,.xoa-base/$(XOA_BASE)/lint/$(linter).mk)
.xoa-base/$(XOA_BASE)/%: .xoa-base/$(XOA_BASE)/.fetched ;
.xoa-base/$(XOA_BASE)/.fetched:
	@rm -rf .xoa-base && git init -q $(@D)
	@git -C $(@D) fetch -q --depth 1 https://github.com/xoadev/xoa-base $(XOA_BASE)
	@git -C $(@D) checkout -q FETCH_HEAD && touch $@

.PHONY: check lint format build test test-lockfiles cli release-files hooks clean

check: lint build test ## Everything CI runs (`make -k check` to see every failure at once)
	@echo "check: OK"

lint: md-lint yaml-lint shell-lint actions-lint typos-lint editorconfig-lint rust-lint ## xoa-base's linters, Rust's included

format: md-format yaml-format shell-format rust-format ## Format the Markdown, the YAML, the scripts and the Rust

build: ## Compile the crate, tests included
	@tools/cargo.sh build

test: ## Run the tests
	@tools/cargo.sh test

test-lockfiles: ## Only the tests that run pnpm and Cargo, with the ones of the PATH
	@tools/cargo.sh test --test lockfiles

cli: ## The static binary (VARIANT=release for the published one; ARCH="x86_64 aarch64" for both)
	@VARIANT=$(VARIANT) ARCH="$(ARCH)" tools/cargo.sh cli

release-files: ## What a release publishes, into release/ (VERSION=X.Y.Z, else dev)
	@VERSION=$(VERSION) tools/release.sh

hooks: ## Install the git hook that refuses a push to main
	@tools/hooks-install.sh

clean: ## Remove build output
	@tools/cargo.sh clean
