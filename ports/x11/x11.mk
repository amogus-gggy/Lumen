X11_WORK_DIR ?= $(abspath $(BUILD)/x11/upstream)
X11_JOBS ?= 8
X11_ROOT := $(X11_WORK_DIR)/root
X11_STAGED := $(X11_WORK_DIR)/.staged
X11_ARCHIVE := $(BUILD)/x11/lumen-x11.cpio
X11_INPUTS := $(wildcard ports/x11/* ports/x11/terminal/* ports/x11/terminal/src/*) \
              sdk/abi.rs sdk/sys.rs desktop/src/sys.rs tools/lumen-clang
X11_PROGRAMS := bin/Xvfb bin/jwm bin/xedit bin/xclock bin/lumdesk bin/bash
DESKTOP_PORTS := $(PORT_ROOT)/bin/hello-std $(PORT_ROOT)/bin/sqlite3 \
                 $(PORT_ROOT)/bin/doom $(PORT_ROOT)/freedoom1.wad

.PHONY: x11 run-desktop

x11: $(X11_ARCHIVE)

$(X11_STAGED): $(X11_INPUTS) $(MUSL_READY) $(MUSL_BRIDGE)
	@mkdir -p $(dir $@)
	sh ports/x11/build.sh "$(CURDIR)" "$(X11_WORK_DIR)" "$(X11_JOBS)"
	touch $@

LUMENTERM_TARGET := $(abspath $(BUILD)/x11/terminal/cargo)

$(PORT_ROOT)/bin/lumenterm: $(X11_STAGED) ports/x11/terminal/Cargo.toml \
                            ports/x11/terminal/Cargo.lock ports/x11/terminal/build.rs \
                            ports/x11/terminal/src/main.rs desktop/src/sys.rs \
                            sdk/abi.rs sdk/sys.rs tools/lumen-cargo $(MUSL_READY) $(MUSL_BRIDGE)
	@mkdir -p $(dir $@)
	CARGO_TARGET_DIR=$(LUMENTERM_TARGET) LUMEN_X11_LIB=$(X11_WORK_DIR)/stage/lib \
		tools/lumen-cargo build --locked --release --manifest-path ports/x11/terminal/Cargo.toml
	cp $(LUMENTERM_TARGET)/x86_64-unknown-linux-musl/release/lumenterm $@

$(X11_ARCHIVE): $(X11_STAGED) $(PORT_ROOT)/bin/lumdesk $(PORT_ROOT)/bin/lumenterm $(DESKTOP_PORTS)
	@mkdir -p $(dir $@)
	cp "$(PORT_ROOT)/bin/lumdesk" "$(X11_ROOT)/bin/lumdesk"
	cp "$(PORT_ROOT)/bin/lumenterm" "$(X11_ROOT)/bin/lumenterm"
	cp "$(PORT_ROOT)/bin/hello-std" "$(X11_ROOT)/bin/hello-std"
	cp "$(PORT_ROOT)/bin/sqlite3" "$(X11_ROOT)/bin/sqlite3"
	cp "$(PORT_ROOT)/bin/doom" "$(X11_ROOT)/bin/doom"
	cp "$(PORT_ROOT)/freedoom1.wad" "$(X11_ROOT)/freedoom1.wad"
	cd "$(X11_ROOT)" && { printf '%s\0' . bin; find bin -mindepth 1 -print0; find usr -print0; printf '%s\0' freedoom1.wad; } | LC_ALL=C sort -z | \
		cpio --null --reproducible -o -H newc --quiet > "$(abspath $@).tmp"
	mv "$@.tmp" "$@"

run-desktop: $(IMAGE) $(QEMU_NVME_IMAGE) $(X11_ARCHIVE)
	$(QEMU) $(QEMU_COMMON) -fw_cfg name=opt/lumen/initrd,file=$(X11_ARCHIVE) \
		-fw_cfg name=opt/lumen/desktop,string=1 -serial stdio
