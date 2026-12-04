PREFIX ?= /usr
CC ?= cc
CFLAGS ?= -O2 -pipe
CFLAGS += -std=c11 -Wall -Wextra -Wpedantic -Wno-format-truncation -Werror=implicit-function-declaration
LDFLAGS ?= -Wl,-O1,--as-needed,-z,relro,-z,now

BIN = omarchy-hwdetect

all: $(BIN)

$(BIN): src/omarchy-hwdetect.c
	$(CC) $(CFLAGS) $(CPPFLAGS) $(LDFLAGS) -o $@ $<

check: $(BIN)
	./tests/run.sh

install: $(BIN)
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/$(BIN)
	install -Dm644 -t $(DESTDIR)$(PREFIX)/share/omarchy/hwdetect/rules.d rules.d/*.rules
	install -Dm644 systemd/omarchy-hwdetect.service $(DESTDIR)$(PREFIX)/lib/systemd/system/omarchy-hwdetect.service
	install -Dm644 udev/90-omarchy-hwdetect.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/90-omarchy-hwdetect.rules

clean:
	rm -f $(BIN)

.PHONY: all check install clean
