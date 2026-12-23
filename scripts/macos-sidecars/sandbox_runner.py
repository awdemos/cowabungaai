import os
import resource
import sys
import traceback


def main():
    code_path = sys.argv[1]
    cpu_limit = int(sys.argv[2])
    try:
        resource.setrlimit(resource.RLIMIT_CPU, (cpu_limit, cpu_limit + 2))
    except Exception:
        pass
    try:
        resource.setrlimit(resource.RLIMIT_FSIZE, (10 * 1024 * 1024, 10 * 1024 * 1024))
    except Exception:
        pass
    try:
        resource.setrlimit(resource.RLIMIT_NOFILE, (512, 512))
    except Exception:
        pass
    sys.path.insert(0, os.getcwd())
    ns = {"__name__": "__main__", "__file__": code_path}
    with open(code_path, "r", encoding="utf-8") as f:
        src = f.read()
    code_obj = compile(src, code_path, "exec")
    exit_code = 0
    try:
        exec(code_obj, ns, ns)
    except SystemExit as e:
        if e.code is None:
            exit_code = 0
        elif isinstance(e.code, int):
            exit_code = e.code
        else:
            print(e.code, file=sys.stderr)
            exit_code = 1
    except BaseException:
        traceback.print_exc()
        exit_code = 1
    try:
        if "matplotlib.pyplot" in sys.modules:
            import matplotlib.pyplot as plt

            nums = plt.get_fignums()
            for i, n in enumerate(nums[:8], start=1):
                fig = plt.figure(n)
                fig.savefig(
                    os.path.join(os.getcwd(), f"plot_{i}.png"),
                    dpi=110,
                    bbox_inches="tight",
                )
    except Exception:
        traceback.print_exc()
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(exit_code)


if __name__ == "__main__":
    main()
