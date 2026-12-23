CFLAGS ?= -O1 -g -Wall -Wextra
LDLIBS  = -ldl -lpthread

all: repro

repro: repro.c
	$(CC) $(CFLAGS) -o $@ $< $(LDLIBS)

clean:
	rm -f repro

distclean: clean
	rm -rf build lib

.PHONY: all clean distclean
