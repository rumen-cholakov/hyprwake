# Fedora COPR calls this ("make srpm") to turn a checkout into a source package.
version := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
outdir ?= .

.PHONY: srpm
srpm:
	command -v cargo git rpmbuild >/dev/null || dnf -y install cargo git-core rpm-build
	mkdir -p target/srpm
	git -c safe.directory="$(CURDIR)" archive --prefix=hyprwake-$(version)/ -o target/srpm/hyprwake-$(version).tar.gz HEAD
	cargo vendor --locked target/srpm/vendor >/dev/null
	tar -C target/srpm -czf target/srpm/hyprwake-$(version)-vendor.tar.gz vendor
	sed "s/^Version:.*/Version:        $(version)/" packaging/hyprwake.spec >target/srpm/hyprwake.spec
	rpmbuild -bs --define "_sourcedir $(CURDIR)/target/srpm" --define "_srcrpmdir $(outdir)" target/srpm/hyprwake.spec
