KDIR ?= /lib/modules/$(shell uname -r)/build
RUSTC ?= /usr/bin/rustc

all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) RUSTC=$(RUSTC) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
