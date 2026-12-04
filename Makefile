PREFIX ?= /usr
CARGO ?= cargo
CARGOFLAGS ?= --locked

BIN = target/release/omarchy-hwdetect

all: $(BIN)

$(BIN): Cargo.toml Cargo.lock $(wildcard src/*.rs)
	$(CARGO) build --release $(CARGOFLAGS)

check: $(BIN)
	$(CARGO) test --release $(CARGOFLAGS)
	./tests/run.sh

install: $(BIN)
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/omarchy-hwdetect
	install -Dm644 -t $(DESTDIR)$(PREFIX)/lib/omarchy/hwdetect.d rules.d/*.hw.lua
	install -Dm644 systemd/omarchy-hwdetect.service $(DESTDIR)$(PREFIX)/lib/systemd/system/omarchy-hwdetect.service
	install -Dm644 udev/90-omarchy-hwdetect.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/90-omarchy-hwdetect.rules

clean:
	$(CARGO) clean

.PHONY: all check install clean
