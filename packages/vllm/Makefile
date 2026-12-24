ARCH ?= amd64
LOCAL_VERSION ?= $(shell git rev-parse --short HEAD)
DOCKER_FLAGS :=

install:
	python -m pip install ../../legacy/cowabunga_sdk
	python -m pip install -e ".[dev]"

download:
	@env $$(cat .env | xargs) python src/model_download.py

dev: download
	@env $$(cat .env | xargs) python -m cowabunga_sdk.cli --app-dir=src/ main:Model

docker: download
	$(MAKE) -C ../.. docker-vllm LOCAL_VERSION=$(LOCAL_VERSION)

	docker run -it --rm \
		--env-file ./.env \
		-v $(PWD)/config.yaml:/cowabungaai/config.yaml \
		-v $(PWD)/.model:/data/.model \
		ghcr.io/awdemos/cowabungaai/vllm:${LOCAL_VERSION}
