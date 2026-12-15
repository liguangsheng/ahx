SHELL := /bin/sh

CARGO ?= cargo
PREFIX ?= $(HOME)/.local
DESTDIR ?=
BINDIR ?= $(DESTDIR)$(PREFIX)/bin
PACKAGE ?= ahx
RELEASE_BIN := target/release/$(PACKAGE)

.PHONY: all build check test fmt fmt-check lint install uninstall smoke clean help

all: build

build:
	$(CARGO) build --locked --release -p $(PACKAGE)

check:
	$(CARGO) check --locked --workspace

test:
	$(CARGO) test --locked --workspace

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

lint:
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings

install: build
	@mkdir -p "$(BINDIR)"
	install -m 0755 "$(RELEASE_BIN)" "$(BINDIR)/$(PACKAGE)"
	@printf 'installed %s -> %s\n' "$(PACKAGE)" "$(BINDIR)/$(PACKAGE)"

uninstall:
	rm -f "$(BINDIR)/$(PACKAGE)"

smoke: build
	python3 scripts/ui_smoke.py --binary "$(RELEASE_BIN)"

clean:
	$(CARGO) clean

help:
	@printf '%s\n' \
	  'make build       构建 release 二进制' \
	  'make install     安装到 $(BINDIR)/$(PACKAGE)' \
	  'make uninstall   删除已安装的二进制' \
	  'make test        运行 workspace 测试' \
	  'make lint        运行严格 Clippy' \
	  'make fmt-check   检查 Rust 格式' \
	  'make smoke       运行真实 PTY 界面测试' \
	  '' \
	  '覆盖安装路径：make install PREFIX=/opt 或 BINDIR=/custom/bin'
