SHELL := /bin/bash
.DEFAULT_GOAL := help
CARGO_FLAGS ?= --locked
MISE_CANDIDATES ?= $(HOME)/.local/bin/mise /opt/homebrew/bin/mise /usr/local/bin/mise
ifeq ($(SYSTEM_TOOLS),1)
RUN :=
else
MISE ?= $(firstword $(shell command -v mise 2>/dev/null) $(wildcard $(MISE_CANDIDATES)))
ifeq ($(strip $(MISE)),)
ifneq ($(filter-out help uninstall,$(or $(MAKECMDGOALS),help)),)
$(error mise が必要です。PATH 上のツールを使う場合は SYSTEM_TOOLS=1 を指定してください)
endif
endif
RUN := $(if $(MISE),"$(MISE)" exec --,)
endif

ifeq ($(OS),Windows_NT)
INSTALL_DIR ?= $(LOCALAPPDATA)/Programs/Game News Nexus
else
INSTALL_DIR ?= /Applications
endif
APP := $(INSTALL_DIR)/Game News Nexus.app
# インストール時はパッケージ作成ツールでそのまま所定の場所に配置する。
INSTALL_REQUESTED := $(filter install,$(MAKECMDGOALS))

.PHONY: help setup dict build release bundle dev test lint fmt fmt-check check ci install uninstall clean

help: ## このヘルプを表示する
	@awk -F ':.*?## ' '/^[a-zA-Z0-9_-]+:.*?## / { printf "  %-16s%s\n", $$1, $$2 }' Makefile

setup: ## ツールチェーン (mise) と依存を取得する
	@if [ -n "$(MISE)" ]; then "$(MISE)" install; fi
	$(RUN) cargo fetch $(CARGO_FLAGS)
	$(MAKE) dict

dict: ## 予定の読み取りに必要な辞書を取得・検証する
	$(RUN) cargo run $(CARGO_FLAGS) -q -p gnn-dict

build: dict ## デバッグ版をビルドする
	$(RUN) cargo build $(CARGO_FLAGS) --workspace

release: dict ## リリース版をビルドする
	$(RUN) cargo build --release $(CARGO_FLAGS) -p gnn-app

bundle: release ## リリース版をアプリにまとめる
ifeq ($(OS),Windows_NT)
	$(RUN) powershell.exe -NoProfile -File scripts/build-installer.ps1 $(if $(INSTALL_REQUESTED),-ForceInstall)
else
ifneq ($(INSTALL_REQUESTED),)
	mkdir -p "$(INSTALL_DIR)"
endif
	$(RUN) bash scripts/bundle-macos.sh $(if $(INSTALL_REQUESTED),--app "$(APP)")
endif

dev: dict ## デバッグ版のアプリを起動する
	$(RUN) cargo run $(CARGO_FLAGS) -p gnn-app

test: dict ## テストを実行する
	$(RUN) cargo test $(CARGO_FLAGS) --workspace

lint: dict ## clippy を警告ゼロで通す
	$(RUN) cargo clippy $(CARGO_FLAGS) --workspace --all-targets -- -D warnings

fmt: ## コードを整形する (書き換える)
	$(RUN) cargo fmt --all

fmt-check: ## 整形済みかを確かめる (書き換えない)
	$(RUN) cargo fmt --all -- --check

check: fmt-check lint ## 整形と静的検査 (書き換えない)

ci: check test ## CI と同じ検査 (書き換えない)

install: bundle ## リリース版のアプリを INSTALL_DIR に入れる

uninstall: ## INSTALL_DIR からアプリを取り除く
ifeq ($(OS),Windows_NT)
	"$(INSTALL_DIR)/unins000.exe"
else
	@test ! -L "$(APP)" && test "$$(plutil -extract CFBundleIdentifier raw "$(APP)/Contents/Info.plist")" = io.github.owayo.game-news-nexus
	trash "$(APP)"
endif

clean: ## ビルド成果物を消す
	$(RUN) cargo clean
