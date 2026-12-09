# EFU sweep for a real PS2 (see efu_sweep.c and HOW-TO.md).
#
# Needs the ps2dev toolchain (https://github.com/ps2dev/ps2dev, release v2.0.0 or newer):
#   export PS2DEV=~/.ps2dev/ps2dev  PS2SDK=$PS2DEV/ps2sdk
#   export PATH=$PATH:$PS2DEV/bin:$PS2DEV/ee/bin:$PS2DEV/iop/bin:$PS2DEV/dvp/bin:$PS2SDK/bin
#   make              -> efu_sweep.elf (the file for the USB stick)
#   make host-check   -> builds points.c on this PC and checks the input list (no PS2 needed)
#
# (c) fROM0, Samuel Arther 2026

EE_BIN = efu_sweep.elf
EE_OBJS = efu_sweep.o points.o
EE_LIBS = -ldebug -lfileXio -lpatches -lcdvd
EE_CFLAGS = -Wall -Wno-unused-function -mno-check-zero-division
# make SWEEP_ONLY=1: a test build for emulators (no IOP reset, no USB; the results stay in RAM)
ifeq ($(SWEEP_ONLY),1)
EE_CFLAGS += -DEFU_SWEEP_ONLY
endif

IRX_FILES = iomanX.irx fileXio.irx bdm.irx bdmfs_fatfs.irx usbd.irx usbmass_bd.irx
EE_OBJS += $(IRX_FILES:.irx=_irx.o)

all: $(EE_BIN)
	$(EE_STRIP) --strip-all $(EE_BIN)

%_irx.c: $(PS2SDK)/iop/irx/%.irx
	$(PS2SDK)/bin/bin2c $< $@ $*_irx

host-check: host_check
	./host_check

host_check: host_check.c points.c points.h
	$(CC) -O2 -Wall -o $@ host_check.c points.c

clean:
	rm -f $(EE_BIN) *.o *_irx.c host_check

.PHONY: all clean host-check

include $(PS2SDK)/samples/Makefile.pref
include $(PS2SDK)/samples/Makefile.eeglobal
