REPORTS := week month days weeks months sessions calls compare predict \
	check rates
PROGRAM := target/release/ai-observer
DATA := $(HOME)/Library/Application Support/ai-observer
POPUP := $(DATA)/popup.app/Contents
CERTIFICATE := $(DATA)/certificate
AGENTS := $(HOME)/Library/LaunchAgents

# What macOS runs from login on. Each job has a .plist file here.
JOBS := proxy popup daily
USER_JOBS = gui/$$(id -u)
STOP = for job in $(JOBS:%=$(USER_JOBS)/ai-observer.%); do \
		launchctl bootout $$job 2>/dev/null; \
		while launchctl print $$job >/dev/null 2>&1; do sleep 0.1; done; \
		launchctl disable $$job; \
	done; \
	while pkill -x ai-popup; do sleep 0.1; done

.PHONY: setup build test lint clean start stop $(REPORTS)

setup:
	asdf plugin add rust
	asdf install rust

build:
	cargo build --release

test:
	cargo test

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

clean:
	cargo clean

start: build
	swiftc -O popup.swift -o target/release/ai-popup
	@$(STOP)
	@mkdir -p "$(POPUP)/MacOS" "$(AGENTS)"
	@install $(PROGRAM) "$(DATA)/"
	@install $(PROGRAM) target/release/ai-popup "$(POPUP)/MacOS/"
	@install -m 644 Info.plist "$(POPUP)/"
	@[ -f "$(CERTIFICATE).pem" ] || (umask 077; \
		openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
		-config certificate.cnf \
		-keyout "$(CERTIFICATE).key" -out "$(CERTIFICATE).pem")
	@set -e; for job in $(JOBS); do \
		file="$(AGENTS)/ai-observer.$$job.plist"; \
		install -m 644 $$job.plist "$$file"; \
		launchctl enable $(USER_JOBS)/ai-observer.$$job; \
		launchctl bootstrap $(USER_JOBS) "$$file"; \
	done
	@sleep 1
	@if launchctl print $(USER_JOBS)/ai-observer.proxy | \
		grep -q "state = running"; then \
		$(PROGRAM) connect && \
		echo "ai-observer is on, also after a restart."; \
	else \
		$(PROGRAM) disconnect; \
		tail -n 1 "$(DATA)/proxy.log"; exit 1; \
	fi

# Uses the installed program, so that it works even if the build fails.
stop:
	@[ ! -x "$(DATA)/ai-observer" ] || "$(DATA)/ai-observer" disconnect
	@$(STOP)
	@echo "ai-observer is off, also after a restart."

$(REPORTS):
	@cargo run --quiet --release -- $@ $(if $(n),-n $(n))
