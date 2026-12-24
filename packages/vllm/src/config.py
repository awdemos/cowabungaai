from confz import BaseConfig, EnvSource
from pydantic import Field


class ConfigOptions(BaseConfig):
    tensor_parallel_size: int = Field(
        default=1,
        ge=1,
        title="GPU Utilization Count",
        description="The number of GPUs to spread the tensor processing across.",
        examples=[1, 2, 4],
    )
    quantization: str = Field(
        default="None",
        title="Quantization Method",
        description=(
            "Quantization method passed to vLLM (for example fp8, awq, gptq, "
            "bitsandbytes, compressed-tensors). Use 'None' or '' for auto-detect."
        ),
        examples=["fp8", "awq", "gptq", "None"],
    )
    load_format: str = Field(
        default="auto",
        title="Load Format",
        description="Model weight load format passed to vLLM (auto, safetensors, pt, dummy, etc.).",
        examples=["auto", "safetensors", "dummy"],
    )
    enforce_eager: bool = Field(
        default=False,
        title="Enable Eager Mode",
        description=(
            "Disable torch.compile and CUDA graphs when True. Avoids runtime "
            "inductor compilation requirements in distroless containers."
        ),
        examples=[True, False],
    )
    gpu_memory_utilization: float = Field(
        default=0.90,
        gt=0.0,
        le=1.0,
        title="GPU Memory Limit",
        description="Fraction of GPU memory allocated to the vLLM engine.",
        examples=[0.80, 0.90],
    )
    distributed_executor_backend: str = Field(
        default="mp",
        title="Executor Backend",
        description=(
            "vLLM distributed executor backend (mp, uni, or ray when Ray is installed). "
            "Replaces legacy engine_use_ray/worker_use_ray flags."
        ),
        examples=["mp", "ray"],
    )
    trust_remote_code: bool = Field(
        default=False,
        title="Trust Downloaded Model Code",
        description="Whether to execute custom modeling code from the model repository.",
        examples=[True, False],
    )


class AppConfig(BaseConfig):
    backend_options: ConfigOptions = Field(default_factory=ConfigOptions)
    CONFIG_SOURCES = [
        EnvSource(
            allow=[
                "tensor_parallel_size",
                "trust_remote_code",
                "enforce_eager",
                "quantization",
                "gpu_memory_utilization",
                "load_format",
                "distributed_executor_backend",
            ],
            prefix="VLLM_",
            remap={
                "tensor_parallel_size": "backend_options.tensor_parallel_size",
                "trust_remote_code": "backend_options.trust_remote_code",
                "enforce_eager": "backend_options.enforce_eager",
                "quantization": "backend_options.quantization",
                "gpu_memory_utilization": "backend_options.gpu_memory_utilization",
                "distributed_executor_backend": "backend_options.distributed_executor_backend",
                "load_format": "backend_options.load_format",
            },
        )
    ]
