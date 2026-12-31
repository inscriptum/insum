.PHONY: install release
install:
	./scripts/install-local.sh

ifneq ($(filter release,$(MAKECMDGOALS)),)
ifneq ($(words $(filter release,$(MAKECMDGOALS))),1)
$(error Specify release exactly once)
endif
release_args := $(filter-out release,$(MAKECMDGOALS))
ifneq ($(words $(release_args)),0)
ifneq ($(words $(release_args)),1)
$(error Specify exactly one of patch, minor or major)
endif
ifneq ($(origin VERSION),undefined)
$(error Specify either a positional release type or VERSION, not both)
endif
release_type := $(release_args)
else
ifeq ($(origin VERSION),undefined)
release_type := patch
else
release_type := $(VERSION)
endif
endif
ifneq ($(release_type),patch)
ifneq ($(release_type),minor)
ifneq ($(release_type),major)
$(error Expected release type patch, minor or major)
endif
endif
endif
.PHONY: patch minor major
patch minor major:
	@:
endif

release:
	node scripts/release.mjs $(release_type)
