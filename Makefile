.PHONY: install release
install:
	./scripts/install-local.sh

release:
	node scripts/release.mjs $(or $(VERSION),patch)
