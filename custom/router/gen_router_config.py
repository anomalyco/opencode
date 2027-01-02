"""Generate LiteLLM router config + OpenCode provider block from opencode.json.

Outputs (in the router directory):
  config.yaml     LiteLLM proxy config
  provider.json   OpenCode provider block to merge
"""
import json
import pathlib
import secrets
import string

ROUTER_DIR = pathlib.Path(__file__).resolve().parent
CFG = ROUTER_DIR.parent / 'opencode.json'

# Providers routed through the LiteLLM proxy, with their auth shape.
PROVIDERS = {
    'tokenharbor':     dict(llm='openai',      api_base='https://tokenharbor.ai/v1',                        key='TOKENHARBOR_API_KEY'),
    'numes':           dict(llm='openrouter',  api_base='https://api.numes.ai/api/v1',                      key='NUMES_API_KEY'),
    'quickway':        dict(llm='openai',      api_base='http://127.0.0.1:8741/v1',                         key='QUICKWAY_API_KEY'),
    'cloudflare':      dict(llm='openai',      api_base='https://api.cloudflare.com/client/v4/accounts/0ebe4669066181087e7f4d6ee7408ca3/ai/v1',
                            key='CLOUDFLARE_API_KEY', extra={'X-Auth-Email': 'CLOUDFLARE_EMAIL', 'X-Auth-Key': 'CLOUDFLARE_API_KEY'}),
    'zai-free':        dict(llm='openai',      api_base='https://api.z.ai/api/paas/v4',                     key='ZAI_API_KEY'),
    'openrouter':      dict(llm='openrouter',  api_base='https://openrouter.ai/api/v1',                     key='OPENROUTER_API_KEY'),
    'gemini-free':     dict(llm='openai',      api_base='https://generativelanguage.googleapis.com/v1beta/openai', key='GEMINI_FREE_API_KEY'),
    'freemodel':       dict(llm='openai',      api_base='https://freemodel.in/v1',                           key='FREEMODEL_API_KEY'),
    'sandbase':        dict(llm='openai',      api_base='https://www.sandbase.ai/v1',                        key='SANDBASE_API_KEY'),
    'xkiro':           dict(llm='openai',      api_base='https://api.xkiro.com/v1',                         key='XKIRO_API_KEY'),
}

# Ordered fallback chains. First entry wins; on 429/503/timeout/connection error
# the router walks down the list. Ordered by measured latency then capability.
AUTO = [
    'xkiro/qwen/qwen3.8-max:free',
    'xkiro/qwen/qwen3-coder-plus:free',
    'xkiro/reflection/beam-contributor:free',
    'xkiro/stealth/glyph-cluster:free',
    'tokenharbor/deepseek-v4.1-flash:free',
    'tokenharbor/deepseek-v4-flash:free',
    'numes/deepseek/deepseek-v4.1-flash:free',
    'freemodel/claude-haiku-5.5',
    'openrouter/openrouter/free',
    'cloudflare/gpt-oss-120b',
    'tokenharbor/mimo-v2.6-flash:free',
    'tokenharbor/mimo-v2.5:free',
    'sandbase/deepseek/deepseek-v4.1-flash-1214:free',
    'sandbase/deepseek/deepseek-v4.1-flash:free',
    'gemini-free/gemini-3.8-flash',
    'gemini-free/gemini-3.7-flash',
    'gemini-free/gemini-3.6-flash',
    'openrouter/z-ai/glm-5.3:free',
    'zai-free/glm-4.7-flash',
    'freemodel/deepseek-v4.1-flash-1017',
    'freemodel/gpt-6-luna',
    'freemodel/glm-5.3-flash',
    'freemodel/grok-4.7',
    'openrouter/nvidia/nemotron-3.5-lightning:free',
    'openrouter/nvidia/nemotron-3-ultra-550b-a55b:free',
    'openrouter/prime-intellect/intellect-4:free',
    'cloudflare/qwen3.8-27b',
    'cloudflare/glm-4.7-flash',
    'gemini-free/gemini-3.5-flash',
    'quickway/quick-smart',
    'quickway/quick-balanced',
    'openrouter/scaledown/toolcall:free',
    'gemini-free/gemma-4-26b-a4b-it',
    'gemini-free/gemma-4-31b-it',
    'openrouter/google/gemma-4-31b-it:free',
    'cloudflare/mistral-small-3.1',
    'cloudflare/llama-4-scout',
    'cloudflare/gpt-oss-20b',
    'quickway/quick-fast',
    'zai-free/glm-4.5-flash',
    'cloudflare/granite-4.0-h-micro',
    'cloudflare/phonellm-mini-alpha-2',
    'openrouter/nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free',
    'openrouter/recursive/flint-v1.1:free',
    'openrouter/~recursive/flint-latest:free',
    'openrouter/~z-ai/glm-latest:free',
    'openrouter/liquid/lfm-3-1.7b:free',
    'cloudflare/llama-3.3-70b-fp8-fast',
    'openrouter/scaledown/toolcall-fast:free',
    'gemini-free/gemini-flash-latest',
    'gemini-free/gemini-flash-lite-latest',
    'gemini-free/gemini-3.5-flash-lite',
]

SMART = [
    'xkiro/qwen/qwen3.8-max:free',
    'xkiro/qwen/qwen3.7-max:free',
    'xkiro/qwen/qwen3-coder-plus:free',
    'xkiro/reflection/beam-contributor:free',
    'xkiro/stealth/glyph-cluster:free',
    'tokenharbor/deepseek-v4.1-flash:free',
    'numes/deepseek/deepseek-v4.1-flash:free',
    'sandbase/deepseek/deepseek-v4.1-flash-1214:free',
    'openrouter/z-ai/glm-5.3:free',
    'freemodel/claude-haiku-5.5',
    'freemodel/gpt-6-luna',
    'freemodel/grok-4.7',
    'openrouter/nvidia/nemotron-3-ultra-550b-a55b:free',
    'cloudflare/gpt-oss-120b',
    'gemini-free/gemini-3.8-flash',
    'zai-free/glm-4.7-flash',
    'tokenharbor/deepseek-v4-flash:free',
    'freemodel/deepseek-v4.1-flash-1017',
    'freemodel/glm-5.3-flash',
    'openrouter/nvidia/nemotron-3.5-lightning:free',
    'sandbase/deepseek/deepseek-v4.1-flash:free',
    'quickway/quick-smart',
    'openrouter/openrouter/free',
    'cloudflare/qwen3.8-27b',
    'tokenharbor/mimo-v2.6-flash:free',
]

FAST = [
    'xkiro/qwen/qwen3.8-omni-flash:free',
    'xkiro/qwen/qwen3.7-flash:free',
    'xkiro/qwen/qwen3.5-flash:free',
    'gemini-free/gemini-flash-lite-latest',
    'gemini-free/gemini-3.5-flash-lite',
    'cloudflare/gpt-oss-20b',
    'cloudflare/llama-4-scout',
    'cloudflare/mistral-small-3.1',
    'cloudflare/granite-4.0-h-micro',
    'cloudflare/phonellm-mini-alpha-2',
    'openrouter/scaledown/toolcall-fast:free',
    'openrouter/liquid/lfm-3-1.7b:free',
    'openrouter/recursive/flint-v1.1:free',
    'quickway/quick-fast',
    'zai-free/glm-4.5-flash',
    'cloudflare/llama-3.3-70b-fp8-fast',
    'tokenharbor/mimo-v2.5:free',
    'gemini-free/gemma-4-26b-a4b-it',
    'gemini-free/gemini-3.8-flash',
    'cloudflare/gpt-oss-120b',
    'tokenharbor/deepseek-v4.1-flash:free',
]

VISION = [
    'xkiro/qwen/qwen3.8-max:free',
    'xkiro/qwen/qwen3.8-omni-flash:free',
    'xkiro/qwen/qwen3-coder-plus:free',
    'xkiro/qwen/qwen3.7-plus:free',
    'gemini-free/gemini-3.8-flash',
    'freemodel/claude-haiku-5.5',
    'freemodel/gpt-6-luna',
    'sandbase/deepseek/deepseek-v4.1-flash-1214:free',
    'gemini-free/gemini-3.7-flash',
    'zai-free/glm-4.6v-flash',
    'openrouter/openrouter/free',
    'openrouter/nvidia/nemotron-3.5-super-vl:free',
    'cloudflare/qwen3.8-27b',
    'cloudflare/gemma-4-26b-a4b-it',
    'gemini-free/gemma-4-26b-a4b-it',
    'cloudflare/mistral-small-3.1',
    'cloudflare/llama-4-scout',
    'openrouter/google/gemma-4-26b-a4b-it:free',
    'freemodel/deepseek-v4.1-flash-1017',
]

AGGREGATES = {'auto': AUTO, 'smart': SMART, 'fast': FAST, 'vision': VISION}


def yq(s):
    """YAML-safe double-quoted scalar."""
    return '"' + str(s).replace('\\', '\\\\').replace('"', '\\"') + '"'


def main():
    cfg = json.loads(CFG.read_text(encoding='utf-8'))
    models = cfg['providers']

    # Collect eligible individual models from opencode.json
    entries = {}   # group name -> dict
    for pid, spec in PROVIDERS.items():
        prov = models.get(pid)
        if not prov:
            print('!! provider missing in opencode.json:', pid)
            continue
        for mid, m in (prov.get('models') or {}).items():
            if not isinstance(m, dict) or m.get('disabled'):
                continue
            caps = m.get('capabilities') or {}
            if not caps.get('tools'):
                continue  # transcription / non-tool models are useless to a coding agent
            lim = m.get('limit') or {}
            group = f'{pid}/{mid}'
            entries[group] = {
                'pid': pid,
                'mid': mid,
                'modelID': m.get('modelID') or mid,
                'ctx': lim.get('context'),
                'out': lim.get('output'),
                'vision': bool(caps.get('input') and 'image' in caps.get('input')),
                'spec': spec,
            }

    # Validate chains against available entries
    for name, chain in AGGREGATES.items():
        missing = [g for g in chain if g not in entries]
        for g in missing:
            print(f'!! chain {name}: unknown group {g} -> dropped')
        AGGREGATES[name] = [g for g in chain if g in entries]
        print(f'chain {name}: {len(AGGREGATES[name])} models')

    unused = sorted(set(entries) - {g for c in AGGREGATES.values() for g in c})
    if unused:
        print('!! models not in any chain (will still be routable individually):')
        for g in unused:
            print('   ', g)

    for g in AGGREGATES['vision']:
        if not entries[g]['vision']:
            print('!! vision chain contains a non-vision model:', g)

    # ---- model_list ----
    lines = ['# Generated by gen_router_config.py - do not edit by hand.', 'model_list:']
    for group in sorted(entries):
        e = entries[group]
        spec = e['spec']
        lines.append(f'  - model_name: {yq(group)}')
        lines.append('    litellm_params:')
        lines.append(f'      model: {yq(spec["llm"] + "/" + e["modelID"])}')
        lines.append(f'      api_base: {yq(spec["api_base"])}')
        lines.append(f'      api_key: {yq("os.environ/" + spec["key"])}')
        if spec.get('extra'):
            lines.append('      extra_headers:')
            for hk, env in spec['extra'].items():
                lines.append(f'        {hk}: {yq("os.environ/" + env)}')
        lines.append('    model_info:')
        lines.append(f'      mode: "chat"')
        lines.append('      supports_function_calling: true')
        lines.append(f'      supports_vision: {str(e["vision"]).lower()}')
        if e['ctx']:
            lines.append(f'      max_input_tokens: {int(e["ctx"])}')
        if e['out']:
            lines.append(f'      max_output_tokens: {int(e["out"])}')

    # Aggregate groups: one deployment (chain head) + fallbacks down the chain
    for name, chain in AGGREGATES.items():
        head = entries[chain[0]]
        spec = head['spec']
        lines.append(f'  - model_name: {yq(name)}')
        lines.append('    litellm_params:')
        lines.append(f'      model: {yq(spec["llm"] + "/" + head["modelID"])}')
        lines.append(f'      api_base: {yq(spec["api_base"])}')
        lines.append(f'      api_key: {yq("os.environ/" + spec["key"])}')
        if spec.get('extra'):
            lines.append('      extra_headers:')
            for hk, env in spec['extra'].items():
                lines.append(f'        {hk}: {yq("os.environ/" + env)}')
        lines.append('    model_info:')
        lines.append('      mode: "chat"')
        lines.append('      supports_function_calling: true')
        if head['ctx']:
            lines.append(f'      max_input_tokens: {int(head["ctx"])}')

    # ---- router settings ----
    lines.append('')
    lines.append('litellm_settings:')
    lines.append('  drop_params: true            # strip params an upstream rejects (reasoning effort etc.)')
    lines.append('  request_timeout: 300')
    lines.append('  set_verbose: false')
    lines.append('')
    lines.append('router_settings:')
    lines.append('  num_retries: 0               # no wasted retry: first failure moves to the next model')
    lines.append('  timeout: 180                 # seconds; hung upstream -> next model')
    lines.append('  allowed_fails: 1             # one failure puts a model in cooldown')
    lines.append('  cooldown_time: 180           # seconds a failed model stays out of the rotation')
    lines.append('  enable_pre_call_checks: true # skip models whose context window cannot fit the request')
    lines.append('  routing_strategy: simple-shuffle')
    lines.append('  fallbacks:')
    for name, chain in AGGREGATES.items():
        rest = [g for g in chain[1:]]
        if not rest:
            continue
        inner = ', '.join(yq(g) for g in rest)
        lines.append(f'    - {yq(name)}: [{inner}]')
    # context-window fallbacks: big-context models catch oversized requests
    big = [g for g in AUTO if entries[g]['ctx'] and entries[g]['ctx'] >= 500000][:6]
    if big:
        lines.append('  context_window_fallbacks:')
        for name in AGGREGATES:
            inner = ', '.join(yq(g) for g in big)
            lines.append(f'    - {yq(name)}: [{inner}]')
    lines.append('')
    lines.append('general_settings:')
    lines.append('  master_key: os.environ/LITELLM_MASTER_KEY')

    cfg_yaml = '\n'.join(lines) + '\n'
    (ROUTER_DIR / 'config.yaml').write_text(cfg_yaml, encoding='utf-8')
    print('wrote config.yaml', len(cfg_yaml), 'bytes,', len(entries) + len(AGGREGATES), 'deployments')

    # ---- OpenCode provider block ----
    oc_models = {}
    for name, chain in AGGREGATES.items():
        ctx = max((entries[g]['ctx'] for g in chain if entries[g]['ctx']), default=200000)
        out = max((entries[g]['out'] for g in chain if entries[g]['out']), default=32000)
        vision = any(entries[g]['vision'] for g in chain)
        oc_models[name] = {
            'name': {'auto': 'auto', 'smart': 'auto smart',
                     'fast': 'auto fast', 'vision': 'auto vision'}[name],
            'limit': {'context': ctx, 'output': out},
            'capabilities': {
                'tools': True,
                'input': ['text', 'image'] if vision else ['text'],
                'output': ['text'],
                'temperature': True,
            },
            'cost': {'input': 0, 'output': 0},
        }
    provider = {
        # NOTE: this block is stored in opencode.json under the provider ID `auto`,
        # so it sorts to the top of /models. See rename_router_to_auto.py.
        'name': 'Auto',
        'env': ['LITELLM_MASTER_KEY'],
        'package': '@opencode/ai/providers/openai-compatible',
        'settings': {
            'baseURL': 'http://127.0.0.1:4000/v1',
            'apiKey': '{env:LITELLM_MASTER_KEY}',
        },
        'models': oc_models,
    }
    (ROUTER_DIR / 'provider.json').write_text(json.dumps(provider, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
    print('wrote provider.json with', len(oc_models), 'models')

    # master key (stable across regenerations - OpenCode and the proxy both use it)
    key_file = ROUTER_DIR / 'master.key'
    if key_file.exists() and key_file.read_text(encoding='utf-8').strip():
        print('master key unchanged (existing master.key kept)')
    else:
        alphabet = string.ascii_letters + string.digits
        key = 'sk-lr-' + ''.join(secrets.choice(alphabet) for _ in range(48))
        key_file.write_text(key, encoding='utf-8')
        print('master key written to master.key')


if __name__ == '__main__':
    main()
