// Runs the playground's corpus on its real backend: Pyodide with the
// WebAssembly build of pyo3_bindgen, loaded from a built site directory.
//
//   PLAYGROUND_SITE      built site (default: ../target/site)
//   PLAYGROUND_NATIVE_CLI  a native `pyo3_bindgen` binary; when set, the browser
//                        output for the fixtures must equal its output byte for byte
//   PLAYGROUND_CARGO=1   also builds and runs the downloaded starter crates
//   PLAYGROUND_OFFLINE=1 skips the cases that install from PyPI
//
// Needs network access for Pyodide's packages from jsDelivr.

import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { loadPyodide } from 'pyodide';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const fixtures = join(here, 'fixtures');
const scratch = mkdtempSync(join(tmpdir(), 'pyo3-bindgen-playground-'));
const catalogFile = existsSync(join(site, 'examples.js'))
  ? join(site, 'examples.js')
  : join(here, '..', 'site', 'examples.js');
const { DEFAULT_EXAMPLE, EXAMPLES, selectStarterBody } = await import(pathToFileURL(catalogFile).href);
// The page's starter-crate archive, from the built site.
const { crateZip } = await import(pathToFileURL(join(site, 'zip.js')).href);
const defaultsFromGenerator = () => toJs(playground.default_options());
// Starter crates pin the PyO3 version the playground itself builds against.
const pyo3Pin = /^pyo3 = \{ version = "=([^"]+)"/m.exec(readFileSync(join(here, '..', 'Cargo.toml'), 'utf8'))[1];

let pyodide;
let playground;
// The page's reading of the bindings, from the built site.
let overview;

const example = (name) => readFileSync(join(site, 'examples', `${name}.py`), 'utf8');
const experiment = (name) => {
  const entry = EXAMPLES[name];
  assert.ok(entry, `catalog has ${name}`);
  return `${example(name).trimEnd()}\n\n${entry.experiment.append}`;
};
// The fenced block of a README that follows `marker`.
const fenced = (text, marker) => text.slice(text.indexOf(marker)).match(/```\w*\n([\s\S]*?)\n```/)[1];

const toJs = (value) => {
  const result = value.toJs({ dict_converter: Object.fromEntries, create_pyproxies: false });
  value.destroy();
  return result;
};

function generateModules(modules, options = {}) {
  return toJs(playground.generate_modules(pyodide.toPy(modules), pyodide.toPy(options)));
}

function generateSource(source, module, options = {}, mainBody = null) {
  const values = [source, module, pyodide.toPy(options)];
  if (mainBody !== null) values.push(mainBody);
  return toJs(playground.generate_source(...values));
}

// The worker shows the line of a Python error that names it; check the same text.
function shownLine(error) {
  const lines = String(error.message).trim().split('\n');
  return lines.findLast((line) => /^[A-Za-z_][\w.]*(Error|Exception)\b/.test(line)) ?? lines.pop();
}

function errorOf(action) {
  try {
    action();
  } catch (error) {
    return shownLine(error);
  }
  assert.fail('expected an error');
}

function copyTree(source, target) {
  pyodide.FS.mkdirTree(target);
  for (const entry of readdirSync(source, { withFileTypes: true })) {
    if (entry.name === '__pycache__') continue;
    const from = join(source, entry.name);
    const to = `${target}/${entry.name}`;
    if (entry.isDirectory()) copyTree(from, to);
    else pyodide.FS.writeFile(to, readFileSync(from));
  }
}

function unzip(bytes, name) {
  const zip = join(scratch, `${name}.zip`);
  writeFileSync(zip, bytes);
  // A clean environment, so that variables meant for the native interpreter do not apply.
  const { PYTHONHOME, PYTHONPATH, ...env } = process.env;
  execFileSync('python3', ['-m', 'zipfile', '-e', zip, scratch], { env });
  return join(scratch, name);
}

before(async () => {
  const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
  pyodide = await loadPyodide();
  assert.equal(pyodide.version, config.pyodide, 'the npm Pyodide must match the site');
  const wheelParts = config.wheel.split('/');
  assert.equal(wheelParts.length, 3, 'the wheel path includes its content digest');
  assert.equal(wheelParts[0], 'wheels');
  const wheel = wheelParts[2];
  const wheelBytes = readFileSync(join(site, config.wheel));
  assert.equal(
    wheelParts[1],
    createHash('sha256').update(wheelBytes).digest('hex'),
    'the manifest wheel directory names its exact wheel bytes',
  );
  pyodide.FS.writeFile(`/tmp/${wheel}`, wheelBytes);
  await pyodide.loadPackage('micropip', { messageCallback: () => {} });
  await pyodide.pyimport('micropip').install(`emfs:/tmp/${wheel}`);
  pyodide.FS.mkdirTree('/playground');
  pyodide.FS.writeFile('/playground/playground.py', readFileSync(join(site, 'playground.py')));
  copyTree(fixtures, '/fixtures');
  pyodide.runPython("import sys; sys.path[:0] = ['/playground', '/fixtures']");
  playground = pyodide.pyimport('playground');
});

after(() => rmSync(scratch, { recursive: true, force: true }));

describe('normal', () => {
  it('generates the example from pasted source', () => {
    const source = example('orbit');
    const result = generateSource(source, 'orbit');
    assert.match(result.code, /pub mod orbit \{/);
    assert.match(result.code, /pub fn pyo3_embed_python_source_code\(/);
    assert.match(result.code, /pub fn period\(\s*py: ::pyo3::marker::Python<'_>,\s*p_semi_major_axis: ::core::primitive::f64,/);
    assert.match(result.code, /pub struct Orbit \{/);
    assert.equal(result.report.complete, true);
    assert.equal(result.report.python.implementation, 'CPython');
    assert.deepEqual(Object.keys(result.files), [
      'src/bindings.rs',
      'src/main.rs',
      'Cargo.toml',
      'README.md',
      'orbit.py',
      '.gitignore',
    ]);
    assert.equal(result.files['src/bindings.rs'], result.code);
    assert.equal(result.files['orbit.py'], source);
    assert.match(result.files['src/main.rs'], /orbit::pyo3_embed_python_source_code\(py\)\?;/);
    assert.match(result.files['src/main.rs'], /\/\/ let value = orbit::period\(py, semi_major_axis\)\?;/);
    assert.ok(
      result.files['Cargo.toml'].includes(`pyo3 = { version = "=${pyo3Pin}", features = ["auto-initialize"] }\n`),
      result.files['Cargo.toml'],
    );
  });

  it('replaces a pasted module when it is pasted again', () => {
    generateSource('X = 1\n', 'scratchpad');
    const result = generateSource('Y: int = 2\ndef f() -> int:\n    return Y\n', 'scratchpad');
    assert.match(result.code, /pub fn f[<(]/);
    assert.doesNotMatch(result.code, /\bX\b/);
  });

  it('preserves a later cached module that takes a pasted name', () => {
    generateSource('VALUE = 1\n', 'pasted_owner');
    generateSource(
      'import sys, types\nmodule = types.ModuleType("pasted_owner")\nmodule.review_marker = "separate-owner"\nsys.modules["pasted_owner"] = module\nVALUE = 2\n',
      'cache_seed',
    );
    assert.match(
      errorOf(() => generateSource('VALUE = 3\n', 'pasted_owner')),
      /^ValueError: Module name pasted_owner is in use\. Choose another name\.$/,
    );
    assert.equal(
      pyodide.runPython("sys.modules['pasted_owner'].review_marker"),
      'separate-owner',
    );

    pyodide.runPython("sys.modules.pop('pasted_owner')");
    const recovered = generateSource('VALUE = 4\n', 'pasted_owner');
    assert.match(recovered.code, /pub mod pasted_owner/);

    generateSource('VALUE = 5\n', 'late_importable');
    pyodide.FS.writeFile('/fixtures/late_importable.py', 'VALUE = 99\n');
    try {
      assert.match(
        errorOf(() => generateSource('VALUE = 6\n', 'late_importable')),
        /^ValueError: Module name late_importable is in use\. Choose another name\.$/,
      );
      assert.equal(pyodide.runPython("sys.modules['late_importable'].VALUE"), 5);
    } finally {
      pyodide.FS.unlink('/fixtures/late_importable.py');
      pyodide.runPython('import importlib; importlib.invalidate_caches()');
    }
    const lateRecovery = generateSource('VALUE: int = 6\n', 'late_importable');
    assert.match(lateRecovery.code, /pub mod late_importable/);
  });

  it('rejects None cache sentinels and permits retry after a failed paste', () => {
    const blockedName = 'none_cache_collision';
    pyodide.runPython(`sys.modules['${blockedName}'] = None`);
    try {
      assert.match(
        errorOf(() => generateSource('VALUE = 1\n', blockedName)),
        new RegExp(`^ValueError: Module name ${blockedName} is in use\\. Choose another name\\.$`),
      );
      assert.equal(pyodide.runPython(`'${blockedName}' in sys.modules and sys.modules['${blockedName}'] is None`), true);
    } finally {
      pyodide.runPython(`sys.modules.pop('${blockedName}', None)`);
    }

    const failedName = 'failed_paste_retry';
    assert.match(
      errorOf(() => generateSource("raise ValueError('first attempt')\n", failedName)),
      /^RuntimeError: ValueError: first attempt$/,
    );
    const recovered = generateSource('VALUE: int = 2\n', failedName);
    assert.match(recovered.code, /pub mod failed_paste_retry/);
  });

  it('preserves errors reading a live class member __module__', async (t) => {
    const cases = [
      ['RuntimeError', "raise RuntimeError('blocked nested class module')"],
      ['AttributeError', "raise AttributeError('blocked nested class module')"],
    ];
    for (const [kind, failure] of cases) {
      const source = `class _ModuleErrorMeta(type):
    def __getattribute__(cls, name):
        if name == '__module__' and type.__getattribute__(cls, '__qualname__') == 'Outer.Inner':
            ${failure}
        return type.__getattribute__(cls, name)

class Outer:
    class Inner(metaclass=_ModuleErrorMeta):
        pass
`;
      await t.test(`${kind} from Outer.Inner.__module__`, () => {
        assert.equal(
          errorOf(() => generateSource(source, `class_member_${kind.toLowerCase()}_module_error`)),
          `RuntimeError: ${kind}: blocked nested class module`,
        );
      });
    }
  });

  it('rejects present non-string live class __module__ metadata', async (t) => {
    const cases = [
      ['None', 'Target.__module__ = None'],
      [
        'an object whose __str__ names an importable module',
        [
          'class _SpoofedModule:',
          '    def __str__(self):',
          "        return 'json'",
          'Target.__module__ = _SpoofedModule()',
        ].join('\n'),
      ],
    ];
    for (const [name, metadata] of cases) {
      await t.test(name, () => {
        const source = ['class Target:', '    pass', metadata, ''].join('\n');
        // Present but non-string defining-module metadata is a generation error;
        // its string representation must not invent an importable origin.
        assert.match(
          errorOf(() => generateSource(source, 'invalid_class_module_metadata')),
          /TypeError/,
        );
      });
    }
  });

  it('generates a Python function when __module__ is None', () => {
    const source = [
      'def callback(value: int) -> int:',
      '    return value',
      'callback.__module__ = None',
      '',
    ].join('\n');
    const result = generateSource(source, 'callable_none_module');
    assert.match(result.code, /pub fn callback[<(]/);
  });

  it('generates a standard-library module', () => {
    const result = generateModules(['math']);
    assert.match(result.code, /pub fn sqrt<'py>/);
    assert.match(result.files['README.md'], /part of the Python standard library/);
    assert.match(
      result.files['README.md'],
      /\n## Regenerate\n\nSame-version CLI:\n\n```sh\ncargo install --locked pyo3_bindgen_cli@\d+\.\d+\.\d+\npyo3_bindgen -m math -o src\/bindings\.rs\n```\n/,
    );
    assert.equal(result.analysis, undefined, 'the analysis is only made on request');
    assert.match(result.files['src/main.rs'], /\/\/ let value = math::\w+\(py/);
  });

  it('generates several modules with options', () => {
    const result = generateModules(['catalog'], { generate_docs: false, traverse_submodules: false });
    assert.doesNotMatch(result.code, /\/\/\/ A star/);
    assert.doesNotMatch(result.code, /pub mod units/);
    assert.match(result.files['README.md'], /Make `catalog` importable by the Python interpreter that PyO3 uses/);
    assert.doesNotMatch(result.files['README.md'], /standard library|pip install/);
  });
});

describe('interactive example experiments', () => {
  it('keeps the default, examples, options, and base fixtures in the shipping catalog', () => {
    assert.equal(DEFAULT_EXAMPLE, 'greeting');
    assert.deepEqual(Object.keys(EXAMPLES), ['greeting', 'shapes', 'palette', 'inventory', 'orbit']);
    assert.deepEqual(
      Object.fromEntries(Object.entries(EXAMPLES).map(([name, entry]) => [name, entry.options])),
      {
        greeting: { call_builders: true, traverse_submodules: false },
        shapes: { call_builders: false, traverse_submodules: false },
        palette: { call_builders: false, traverse_submodules: false },
        inventory: { call_builders: false, traverse_submodules: false },
        orbit: { call_builders: false, traverse_submodules: false },
      },
    );
    for (const name of Object.keys(EXAMPLES)) {
      assert.equal(typeof EXAMPLES[name].experiment.label, 'string', name);
      assert.ok(EXAMPLES[name].experiment.append.endsWith('\n'), `${name} experiment ends with a newline`);
      assert.equal(EXAMPLES[name].experiment.item, {
        greeting: 'greet_many',
        shapes: 'Rectangle',
        palette: 'is_warm',
        inventory: 'affordable',
        orbit: 'low_earth_orbit',
      }[name]);
    }
    assert.match(example('greeting'), /def greet\(/);
    assert.match(example('shapes'), /class Shape:/);
    assert.match(example('palette'), /class Colour\(enum\.Enum\):/);
    assert.match(example('inventory'), /class Item:/);
    assert.match(example('orbit'), /class Orbit:/);
  });

  it('generates all five catalog additions as the expected Rust APIs', () => {
    const generated = Object.fromEntries(Object.keys(EXAMPLES).map((name) => {
      const result = generateSource(experiment(name), name, EXAMPLES[name].options);
      assert.equal(result.report.complete, true, name);
      return [name, result.code];
    }));

    assert.match(generated.greeting, /pub fn greet_many[<(]/);
    assert.match(generated.greeting, /p_names: &\[::std::string::String\]/);
    assert.match(generated.greeting, /PyResult<::std::vec::Vec<::std::string::String>>/);

    assert.match(generated.shapes, /pub struct Rectangle/);
    assert.match(generated.shapes, /pub struct Shape/);
    assert.match(generated.shapes, /fn describe\b/, 'inherited Shape method remains available');
    assert.match(generated.shapes, /fn area\b/);

    assert.match(generated.palette, /pub enum Colour/);
    assert.match(generated.palette, /pub fn is_warm[<(]/);
    assert.match(generated.palette, /colour: &Colour/);
    assert.match(generated.palette, /PyResult<::core::primitive::bool>/);

    assert.match(generated.inventory, /pub struct Item/);
    assert.match(generated.inventory, /items: &\[Item\]/);
    assert.match(generated.inventory, /pub fn affordable[<(]/);
    assert.match(generated.inventory, /PyResult<::std::vec::Vec<Item>>/);

    assert.match(generated.orbit, /pub struct Orbit/);
    assert.match(generated.orbit, /pub fn low_earth_orbit[<(]/);
    assert.match(generated.orbit, /altitude: ::core::primitive::f64/);
    assert.match(generated.orbit, /PyResult<Orbit>/);
  });

  it('generates useful starters only for exact catalog source and option snapshots', () => {
    const defaults = defaultsFromGenerator();
    for (const [name, entry] of Object.entries(EXAMPLES)) {
      const base = example(name);
      const options = { ...defaults, ...entry.options };
      for (const source of [base, experiment(name)]) {
        const mainBody = selectStarterBody(source, name, options, defaults, base);
        assert.equal(typeof mainBody, 'string', `${name} exact catalog source selects a starter`);
        assert.match(mainBody, new RegExp(`${name}::`), `${name} starter calls its generated binding`);
        assert.match(mainBody, /assert(?:_eq|!)/, `${name} starter checks a result`);
        assert.match(mainBody, /println!\(/, `${name} starter prints a result`);

        const result = generateSource(source, name, options, mainBody);
        assert.equal(result.files[`${name}.py`], source, `${name} source is the generated crate input`);
        assert.match(result.files['src/main.rs'], new RegExp(`${name}::`), `${name} main calls its binding`);
        assert.match(result.files['src/main.rs'], /assert(?:_eq|!)/, `${name} main checks a result`);
        assert.match(result.files['src/main.rs'], /println!\(/, `${name} main prints a result`);
        assert.match(result.files['src/main.rs'], new RegExp(`${name}::pyo3_embed_python_source_code\\(py\\)\\?;`));
        assert.match(result.files['README.md'], new RegExp(`\\b${name}\\.py\\b`), `${name} README names the source file`);
        assert.equal(
          selectStarterBody(source, name, { ...options, analysis: true, max_output_bytes: 1024 }, defaults, base),
          mainBody,
          `${name} page-only options do not change starter identity`,
        );

        const changedOptions = { ...options, call_builders: !options.call_builders };
        assert.equal(selectStarterBody(source, name, changedOptions, defaults, base), null, `${name} changed option falls back`);
        const genericOptions = pyodide.toPy(changedOptions);
        const fallback = toJs(playground.generate_source(source, name, genericOptions));
        assert.equal(fallback.files['src/main.rs'], generateSource(source, name, changedOptions).files['src/main.rs'], `${name} fallback matches ordinary generic generation`);
        assert.match(fallback.files['src/main.rs'], /pyo3_embed_python_source_code\(py\)\?;/, `${name} fallback still loads its source`);
        assert.doesNotMatch(fallback.files['src/main.rs'], /assert(?:_eq|!)|println!\("(?:Greeting|Shapes|Palette|Inventory|Orbit)/,
          `${name} fallback has no calls or outputs from the selected starter`);

        const editedSource = `${source}\n# visitor edit\n`;
        assert.equal(selectStarterBody(editedSource, name, options, defaults, base), null, `${name} edited source falls back`);
        assert.equal(selectStarterBody(source, `renamed_${name}`, options, defaults, base), null, `${name} renamed module falls back`);
        const changedFamily = { ...options, generate_classes: false };
        assert.equal(selectStarterBody(source, name, changedFamily, defaults, base), null, `${name} changed class option falls back`);
        const blocked = { ...options, blocklist_names: [entry.experiment.item] };
        assert.equal(selectStarterBody(source, name, blocked, defaults, base), null, `${name} changed blocklist falls back`);

        const archiveName = `${name}_starter`;
        const archive = crateZip(result.files, archiveName);
        const folder = unzip(archive, archiveName);
        assert.equal(readFileSync(join(folder, 'src', 'main.rs'), 'utf8'), result.files['src/main.rs'], `${name} archive keeps the visible starter`);
        assert.equal(readFileSync(join(folder, `${name}.py`), 'utf8'), source, `${name} archive keeps the matching Python source`);
      }
    }
  });

  it('treats pasted text as Python source, never JavaScript', () => {
    const marker = '__pyo3_bindgen_corpus_js_probe';
    delete globalThis[marker];
    assert.match(
      errorOf(() => generateSource(`globalThis.${marker} = true\n`, 'js_probe')),
      /^RuntimeError: NameError: name 'true' is not defined$/,
    );
    assert.equal(globalThis[marker], undefined);
  });
});

describe('options', () => {
  const defaults = () => toJs(playground.default_options());

  it('offers the generator defaults', () => {
    const values = defaults();
    assert.deepEqual(values.blocklist_names, ['builtins', 'testing', 'tests', 'test']);
    for (const key of ['generate_docs', 'generate_classes', 'traverse_submodules', 'deduplicate_inherited_members']) {
      assert.equal(values[key], true, key);
    }
    for (const key of ['include_private', 'generate_dependencies', 'strict_completeness', 'call_builders']) {
      assert.equal(values[key], false, key);
    }
    // Passing the defaults explicitly changes nothing.
    assert.equal(generateModules(['catalog'], values).code, generateModules(['catalog']).code);
  });

  it('accepts every option the page offers', () => {
    const base = generateModules(['catalog']).code;
    for (const [key, value] of Object.entries(defaults())) {
      const flipped = typeof value === 'boolean' ? !value : ['star'];
      const result = generateModules(['catalog'], { [key]: flipped });
      assert.match(result.code, /pub mod catalog \{/, key);
      if (['generate_docs', 'generate_classes', 'traverse_submodules', 'call_builders'].includes(key)) {
        assert.notEqual(result.code, base, `${key} changes the bindings`);
      }
    }
    // The other options change bindings of code that they apply to.
    const source = [
      'import fractions',
      '',
      'def _hidden() -> int:',
      '    return 1',
      '',
      'def half(x: fractions.Fraction) -> fractions.Fraction:',
      '    return x / 2',
      '',
    ].join('\n');
    const plain = generateSource(source, 'option_cases').code;
    assert.match(plain, /fn half/);
    assert.doesNotMatch(plain, /fn _hidden/);
    assert.match(generateSource(source, 'option_cases', { include_private: true }).code, /fn _hidden/);
    assert.doesNotMatch(generateSource(source, 'option_cases', { blocklist_names: ['half'] }).code, /fn half/);
    assert.ok(generateSource(source, 'option_cases', { generate_dependencies: true }).code !== plain, 'generate_dependencies changes the bindings');
    // Inherited members are shared only where that shrinks the output, as in argparse.
    const shared = generateModules(['argparse']).code;
    assert.ok(generateModules(['argparse'], { deduplicate_inherited_members: false }).code.length > shared.length, 'deduplicate_inherited_members');
  });

  it('adds call builders', () => {
    const result = generateSource(example('greeting'), 'greeting', { call_builders: true });
    assert.match(result.code, /fn greet_builder/);
    assert.doesNotMatch(generateSource(example('greeting'), 'greeting').code, /fn greet_builder/);
  });

  it('maps every typed position in the analysis', () => {
    const result = generateSource(example('inventory'), 'inventory', { analysis: true });
    const analysis = JSON.parse(result.analysis);
    const mapping = (symbol, kind) =>
      analysis.positions.find((position) => position.identity.symbol === symbol && position.identity.position.kind === kind)?.mappings[0];
    assert.equal(mapping('inventory.total', 'parameter').emitted_type.replace(/\s/g, ''), '&[Item]');
    assert.equal(mapping('inventory.find', 'return').emitted_type.replace(/\s/g, ''), '::std::option::Option<Item>');
    assert.equal(mapping('inventory.Item.name', 'getter').effective_annotation.spelling, 'str');
    // A homogeneous tuple has no fixed Rust tuple type, and the analysis says why.
    const bounds = mapping('inventory.bounds', 'parameter');
    assert.deepEqual(bounds.components.flatMap((component) => component.parameter_reasons), ['tuple_elements_erased']);
  });

  it('documents how to regenerate with the changed options', () => {
    const cli = generateModules(['catalog'], { include_private: true, traverse_submodules: false }).files['README.md'];
    assert.match(cli, /`include_private = true`, `traverse_submodules = false`/);
    assert.match(cli, /\npyo3_bindgen -m catalog --include-private --no-traverse-submodules -o src\/bindings\.rs\n/);
    assert.match(fenced(cli, '```rust'), /\.include_private\(true\)\n {8}\.traverse_submodules\(false\)\n/);
    // An option without a flag leaves the command out.
    const script = generateModules(['catalog'], { generate_docs: false }).files['README.md'];
    assert.doesNotMatch(script, /pyo3_bindgen -m/);
    assert.match(script, /\.generate_docs\(false\)/);
    // Pasted code generates from its file at build time.
    const source = generateSource(example('greeting'), 'greeting', { call_builders: true }).files['README.md'];
    assert.doesNotMatch(source, /pyo3_bindgen -m/);
    assert.match(source, /\.module_from_str\(&std::fs::read_to_string\("greeting\.py"\)\?, "greeting"\)\?/);
    assert.match(source, /GenerationOptions::new\(\)\.with_call_builders\(true\)/);
  });

  it('pins the exact generator commit when the build knows it', () => {
    playground.configure('0123456789abcdef0123456789abcdef01234567');
    try {
      const readme = generateModules(['math']).files['README.md'];
      assert.match(readme, /`pyo3_bindgen = \{ git = "https:\/\/github\.com\/AndrejOrsula\/pyo3_bindgen", rev = "0123456789abcdef0123456789abcdef01234567" \}`/);
      assert.match(readme, /cargo install --locked --git https:\/\/github\.com\/AndrejOrsula\/pyo3_bindgen --rev 0123456789abcdef0123456789abcdef01234567 pyo3_bindgen_cli/);
      assert.doesNotMatch(readme, /wait for its release/);
    } finally {
      playground.configure('');
    }
    const unpinned = generateModules(['math']).files['README.md'];
    assert.doesNotMatch(unpinned, /rev = /);
    assert.match(
      unpinned,
      /Regeneration needs version \d+\.\d+\.\d+ on crates\.io\./,
    );
    assert.match(
      unpinned,
      /Until then, regenerate in the browser and download a new crate\./,
    );
    assert.match(
      unpinned,
      /`src\/bindings\.rs` builds without the generator\./,
    );
    playground.configure('not a commit');
    assert.doesNotMatch(generateModules(['math']).files['README.md'], /rev = /);
  });
});

describe('overview', () => {
  before(async () => {
    overview = await import(pathToFileURL(join(site, 'overview.js')).href);
  });

  it('describes the Python items beside the bindings', () => {
    const { python_api: api } = generateSource(example('orbit'), 'orbit');
    assert.deepEqual(api['orbit.period'], {
      kind: 'function',
      signature: '(semi_major_axis: float) -> float',
      doc: 'Orbital period in seconds for a semi-major axis in metres.',
    });
    assert.equal(api['orbit.Orbit'].signature, '(semi_major_axis: float, eccentricity: float = 0.0)');
    assert.deepEqual(api['orbit.Orbit.apoapsis'], { kind: 'property', type: 'float', doc: "Farthest distance from the Earth's centre in metres." });
    assert.deepEqual(api['orbit.MU_EARTH'], { kind: 'value', type: 'float' });
    assert.deepEqual(Object.keys(api).filter((path) => /(^|\.)_/.test(path)), [], 'no private or special names');
    const { python_api: dataclass } = generateSource(example('inventory'), 'inventory');
    assert.deepEqual(dataclass['inventory.Item.tags'], { kind: 'attribute', type: 'list[str]' });
    const { python_api: enums } = generateSource(example('palette'), 'palette');
    assert.deepEqual(enums['palette.Finish'].members, ["MATTE = 'matte'", "GLOSS = 'gloss'"]);
    const { python_api: aliases } = generateSource('import enum\n\nclass E(enum.Enum):\n    A = 1\n    B = 1\n', 'aliases');
    assert.deepEqual(aliases['aliases.E'].members, ['A = 1', 'B = 1'], 'aliases are members too');
    const { python_api: objects } = generateSource('import enum\n\nclass E(enum.Enum):\n    A = object()\n', 'objects');
    assert.deepEqual(objects['objects.E'].members, ['A = <object object>'], 'no memory addresses');
    // The item limit also bounds the members of one class.
    pyodide.runPython('import playground; playground.PYTHON_API_LIMIT = 3');
    try {
      assert.equal(pyodide.runPython("len(playground.python_api(['orbit']))"), 3);
    } finally {
      pyodide.runPython('playground.PYTHON_API_LIMIT = 5000');
    }
  });

  it('keeps annotations that Python cannot evaluate as written', () => {
    const source = 'def f(x: Missing) -> "Other":\n    return x\n\nclass C:\n    y: Undefined\n';
    const result = generateSource(source, 'unresolved');
    assert.match(result.code, /pub fn f[<(]/);
    assert.equal(result.python_api['unresolved.f'].signature, '(x: Missing) -> Other');
    assert.deepEqual(result.python_api['unresolved.C.y'], { kind: 'attribute', type: 'Undefined' });
    // Standard-library modules defer annotations too.
    const json = generateModules(['json']).python_api;
    assert.match(json['json.dumps'].signature, /^\(obj, \*, skipkeys=False/);
    assert.doesNotMatch(JSON.stringify(json), / at 0x[0-9a-f]+/, 'no memory addresses');
  });

  it('pairs each binding with its Rust items', () => {
    const [orbit] = overview.parseBindings(generateSource(example('orbit'), 'orbit').code);
    assert.equal(orbit.path, 'orbit');
    const [cls] = orbit.classes;
    assert.equal(cls.name, 'Orbit');
    assert.equal(cls.constructor.signature, "fn new(py: Python<'_>, p_semi_major_axis: f64, p_eccentricity: f64) -> PyResult<Self>");
    assert.deepEqual(cls.methods.map((method) => method.name), ['period', 'apoapsis']);
    const attribute = orbit.functions.find((item) => item.name === 'MU_EARTH');
    assert.equal(attribute.setter.signature, "fn set_MU_EARTH(py: Python<'_>, p_value: f64) -> PyResult<()>");
    assert.deepEqual(orbit.functions.map((item) => item.name), ['period', 'MU_EARTH']);

    const [palette] = overview.parseBindings(generateSource(example('palette'), 'palette').code);
    assert.deepEqual(palette.enums.map((item) => item.variants.map((variant) => `${variant.python}:${variant.rust}`)), [['RED:Red', 'GREEN:Green', 'BLUE:Blue'], ['MATTE:Matte', 'GLOSS:Gloss']]);

    const reCode = generateModules(['re']).code;
    const reLines = reCode.split('\n');
    const [re] = overview.parseBindings(reCode);
    const flag = re.enums.find((item) => item.name === 'RegexFlag');
    assert.ok(flag, 'the flag newtype is listed as an enum');
    assert.ok(!re.classes.some((item) => item.name === 'RegexFlag'), 'the flag newtype is not listed as a class');
    assert.ok(flag.variants.some((variant) => variant.python === 'IGNORECASE' && variant.rust === 'Ignorecase'), 'flags list their members');
    const ignorecase = flag.variants.find((variant) => variant.python === 'IGNORECASE');
    assert.match(reLines[flag.line - 1], /^    pub struct RegexFlag\(::core::primitive::u64\);$/);
    assert.match(reLines[ignorecase.line - 1], /^        pub const Ignorecase: RegexFlag/);
    assert.ok(re.classes.some((item) => item.name === 'Pattern'), 'a PyObject-backed struct remains a class');

    for (const type of ['u64', '::core::primitive::u64']) {
      for (const wrapped of [false, true]) {
        const field = wrapped ? `\n        ${type},\n    ` : type;
        const fixture = `pub mod flags {\n    pub struct TestFlag(${field});\n    impl TestFlag {\n        #[doc(alias = "ACTIVE")]\n        pub const Active: TestFlag = TestFlag(1u64);\n    }\n}\n`;
        const fixtureLines = fixture.split('\n');
        const [parsed] = overview.parseBindings(fixture);
        const parsedFlag = parsed.enums.find((item) => item.name === 'TestFlag');
        assert.ok(parsedFlag, `${wrapped ? 'wrapped ' : ''}${type} flag newtype is listed`);
        assert.ok(!parsed.classes.some((item) => item.name === 'TestFlag'), `${type} flag newtype is not a class`);
        assert.deepEqual(parsedFlag.variants.map(({ python, rust }) => [python, rust]), [['ACTIVE', 'Active']]);
        assert.equal(parsedFlag.line, 2);
        assert.match(fixtureLines[parsedFlag.line - 1], /^    pub struct TestFlag\(/);
        assert.match(fixtureLines[parsedFlag.variants[0].line - 1], /^        pub const Active: TestFlag/);
      }
    }
    for (const fields of ['u64, u32', 'custom::u64']) {
      const [parsed] = overview.parseBindings(`pub mod structs {\n    pub struct TestStruct(${fields});\n}\n`);
      assert.ok(parsed.classes.some((item) => item.name === 'TestStruct'), `${fields} stays an ordinary struct`);
      assert.ok(!parsed.enums.some((item) => item.name === 'TestStruct'), `${fields} is not a flag`);
    }

    const [greeting] = overview.parseBindings(generateSource(example('greeting'), 'greeting', { call_builders: true }).code);
    const greet = greeting.functions.find((item) => item.name === 'greet');
    assert.deepEqual(greet.builder.steps, ['with_greeting', 'with_punctuation', 'with_shout', 'call']);
    assert.ok(!greeting.functions.some((item) => item.name.endsWith('_builder')), 'builders pair with their functions');

    // Every class, enum and flag is listed, and every line that the overview
    // points at starts its item in the bindings.
    for (const modules of [['math'], ['json'], ['re'], ['xml'], ['catalog']]) {
      const { code } = generateModules(modules);
      const lines = code.split('\n');
      const parsed = overview.parseBindings(code);
      assert.deepEqual(parsed.map((module) => module.path).slice(0, 1), modules);
      const declared = lines.filter((line) => /^\s*pub (?:struct|enum) \w+(?![\w<])/.test(line)).length;
      assert.equal(parsed.reduce((sum, module) => sum + module.classes.length + module.enums.length, 0), declared, modules.join(' '));
      const items = parsed.flatMap((module) => [...module.functions, ...module.classes, ...module.classes.flatMap((item) => item.methods), ...module.enums]);
      assert.ok(items.length > 0, modules.join(' '));
      for (const item of items) assert.match(lines[item.line - 1], new RegExp(`\\b(?:fn|struct|enum) (?:r#)?${item.name}\\b`), `${modules} ${item.name}`);
    }
  });

  it('finds the definitions in pasted Python', () => {
    const lines = overview.pythonLines('class A:\n    """Doc.\n    Returns: x\n    """\n    x: int = 1\n\n    def f(self):\n        y = 2\n\nif True:\n    z = 1\nB = 2\n');
    assert.deepEqual([...lines], [['A', 1], ['A.x', 5], ['A.f', 7], ['B', 12]]);
    // An escaped delimiter does not end the string.
    const escaped = overview.pythonLines('X = """a \\"""\ndef not_code():\n"""\ndef g():\n    pass\n');
    assert.deepEqual([...escaped], [['X', 1], ['g', 4]]);
  });
});

describe('invalid', () => {
  const cases = [
    ['a syntax error', () => generateSource('def f(:\n    pass\n', 'broken'), /^RuntimeError: SyntaxError: invalid syntax/],
    ['an import-time exception', () => generateSource("raise ValueError('boom')\n", 'boom'), /^RuntimeError: ValueError: boom$/],
    ['a missing module', () => generateModules(['does_not_exist']), /^RuntimeError: ModuleNotFoundError: No module named 'does_not_exist'$/],
    ['an invalid module name', () => generateSource('x = 1\n', '1abc'), /^ValueError: '1abc' is not a Python module name$/],
    ['a Rust keyword', () => generateSource('x = 1\n', 'type'), /uses the keyword 'type', which Rust cannot name$/],
    ['the Rust type keyword Self', () => generateSource('x = 1\n', 'Self'), /uses the keyword 'Self', which Rust cannot name$/],
    ['an underscore name', () => generateSource('x = 1\n', '_'), /uses the keyword '_', which Rust cannot name$/],
    ['a dotted name for pasted code', () => generateSource('x = 1\n', 'a.b'), /^ValueError: Pasted code needs a top-level module name, such as orbit\.$/],
    ['a name that shadows a module', () => generateSource('x = 1\n', 'json'), /^ValueError: Module name json is in use\. Choose another name\.$/],
    ['a name that shadows an unimported standard module', () => generateSource('x = 1\n', 'colorsys'), /^ValueError: Module name colorsys is in use\. Choose another name\.$/],
    ['a skipped name that is not a Python name', () => generateModules(['math'], { blocklist_names: ['$(x)'] }), /^ValueError: '\$\(x\)' is not a Python name and cannot name an attribute$/],
    ['no module', () => generateModules([' ']), /^ValueError: Enter at least one importable module, such as math\.$/],
    ['an unknown option', () => generateModules(['math'], { bogus: true }), /^ValueError: unknown option: bogus$/],
    ['a wrongly typed option', () => generateModules(['math'], { generate_docs: 'yes' }), /^TypeError: /],
  ];
  for (const [name, action, expected] of cases) {
    it(`reports ${name}`, () => assert.match(errorOf(action), expected));
  }

  it('leaves the shadowed modules intact', () => {
    assert.equal(pyodide.runPython('import json; json.dumps([1])'), '[1]');
    assert.equal(pyodide.runPython("import colorsys; hasattr(colorsys, 'rgb_to_hsv')"), true);
  });
});

describe('incomplete and over limit', () => {
  it('marks a partly readable package as incomplete with warnings', () => {
    const result = generateModules(['xml']);
    assert.equal(result.report.complete, false);
    const warnings = result.report.diagnostics.filter((d) => d.severity !== 'info');
    assert.ok(warnings.some((d) => d.severity === 'warning'), JSON.stringify(warnings.slice(0, 3)));
    assert.ok(warnings.every((d) => typeof d.code === 'string' && typeof d.message === 'string'));
    // Strict completeness turns the gaps into an error.
    assert.match(errorOf(() => generateModules(['xml'], { strict_completeness: true })), /strict completeness failed/);
  });

  it('stops at the output limit', () => {
    assert.match(
      errorOf(() => generateModules(['json'], { max_output_bytes: 1000 })),
      /^RuntimeError: resource limit exceeded for output_bytes during emission: observed \d+, limit 1000$/,
    );
  });

  it('executes pasted source once when oversized analysis is omitted', () => {
    const probe = '_pyo3_bindgen_playground_analysis_probe';
    const functions = Array.from(
      { length: 6000 },
      (_, index) => `def f${index}(value: int) -> int: return value`,
    ).join('\n');
    const source = `import sys, types\nprobe = sys.modules.setdefault('${probe}', types.SimpleNamespace(runs=0))\nprobe.runs += 1\n${functions}\n`;
    const runs = () => pyodide.runPython(`sys.modules['${probe}'].runs`);
    const withoutOperationId = ({ operation_id, ...report }) => report;

    try {
      const analyzedFallback = generateSource(source, 'analysis_overflow_probe', {
        analysis: true,
        generate_docs: false,
      });
      assert.equal(analyzedFallback.analysis, undefined);
      assert.ok(analyzedFallback.code.length > 0);
      assert.equal(runs(), 1, 'the oversized-analysis request executes pasted source once');
      assert.match(analyzedFallback.report.operation_id, /^op:fnv1a64:[0-9a-f]{16}$/);

      pyodide.runPython(`sys.modules['${probe}'].runs = 0`);
      const ordinary = generateSource(source, 'analysis_overflow_probe', {
        generate_docs: false,
      });
      assert.equal(runs(), 1, 'ordinary generation executes pasted source once after counter reset');
      assert.match(ordinary.report.operation_id, /^op:fnv1a64:[0-9a-f]{16}$/);
      assert.notEqual(analyzedFallback.report.operation_id, ordinary.report.operation_id);
      assert.equal(analyzedFallback.code, ordinary.code);
      assert.deepEqual(
        withoutOperationId(analyzedFallback.report),
        withoutOperationId(ordinary.report),
        'all report fields other than the operation identity match',
      );

      pyodide.runPython(`sys.modules['${probe}'].runs = 0`);
      const repeatedFallback = generateSource(source, 'analysis_overflow_probe', {
        analysis: true,
        generate_docs: false,
      });
      assert.equal(runs(), 1, 'a repeated oversized-analysis request executes pasted source once');
      assert.equal(repeatedFallback.code, analyzedFallback.code);
      assert.equal(repeatedFallback.report.operation_id, analyzedFallback.report.operation_id);
      assert.deepEqual(repeatedFallback.report, analyzedFallback.report);
    } finally {
      pyodide.runPython(`sys.modules.pop('${probe}', None)`);
    }
  });

  it('rejects a limit above the playground policy', () => {
    assert.match(errorOf(() => generateModules(['json'], { max_output_bytes: 1 << 30 })), /^ValueError: max_output_bytes must be between/);
  });

  it('cannot measure memory in the browser', () => {
    // The report must not invent an RSS figure on a target that cannot measure it.
    const result = generateSource('x = 1\n', 'tiny');
    assert.doesNotMatch(JSON.stringify(result.report), /"peak_rss/);
  });
});

describe('starter crate', () => {
  it('packs every file under one folder with fixed timestamps', () => {
    const result = generateSource(example('orbit'), 'orbit');
    const bytes = crateZip(result.files, 'orbit_bindings');
    const again = crateZip(result.files, 'orbit_bindings');
    assert.deepEqual(bytes, again, 'the archive is deterministic');
    const folder = unzip(bytes, 'orbit_bindings');
    for (const [path, text] of Object.entries(result.files)) {
      assert.equal(readFileSync(join(folder, path), 'utf8'), text, path);
    }
  });
});

describe('PyPI', { skip: process.env.PLAYGROUND_OFFLINE === '1' }, () => {
  it('installs a pure-Python package and finds its modules', async () => {
    const installed = toJs(await playground.install('attrs'));
    assert.equal(installed.name, 'attrs');
    assert.deepEqual(installed.modules, ['attr', 'attrs']);
    const pin = new RegExp(`pip install attrs==${installed.version.replace(/\./g, '\\.')}\n`);
    assert.match(generateModules(['attrs']).files['README.md'], pin);
    // The `attr` module comes from the `attrs` distribution.
    assert.match(generateModules(['attr']).files['README.md'], pin);
  });

  it('reports a package without a usable wheel', async () => {
    const error = await playground.install('pyyaml-include==0.0.0').then(() => assert.fail('expected an error'), (e) => e);
    assert.match(shownLine(error), /^ValueError: Can't find a pure Python 3 wheel for 'pyyaml-include==0\.0\.0'\.$/);
  });

  it('rejects a requirement that is not a package requirement', async () => {
    await assert.rejects(
      playground.install('attrs; rm -rf /'),
      /'attrs; rm -rf \/' is not a valid package requirement, such as attrs or attrs==25\.3\.0/,
    );
  });
});

describe('native equivalence', { skip: !process.env.PLAYGROUND_NATIVE_CLI }, () => {
  for (const module of ['catalog', 'catalog.units']) {
    it(`matches the native CLI byte for byte for ${module}`, () => {
      const browser = generateModules([module]).code;
      const native = execFileSync(process.env.PLAYGROUND_NATIVE_CLI, ['-m', module], {
        cwd: fixtures,
        env: { ...process.env, PYTHONPATH: fixtures, PYTHONDONTWRITEBYTECODE: '1' },
        encoding: 'utf8',
        maxBuffer: 64 << 20,
      });
      assert.equal(browser, native);
    });
  }
});

describe('starter crates run', { skip: process.env.PLAYGROUND_CARGO !== '1' }, () => {
  const crates = [
    ['orbit', () => generateSource(example('orbit'), 'orbit')],
    ['math', () => generateModules(['math'])],
    ['catalog', () => generateModules(['catalog'])],
  ];
  for (const [name, generate] of crates) {
    it(`builds and runs the ${name} crate`, () => {
      const result = generate();
      const crate = `${name}_bindings`;
      const folder = unzip(crateZip(result.files, crate), crate);
      const run = spawnSync('cargo', ['run', '--quiet'], {
        cwd: folder,
        env: { ...process.env, CARGO_TARGET_DIR: join(scratch, 'target'), PYTHONPATH: fixtures },
        encoding: 'utf8',
      });
      assert.equal(run.status, 0, run.stderr);
      assert.match(run.stdout, new RegExp(`^Python module ready: <module '${name}'`));
    });
  }

  it('compiles and runs all five default and guided starter programs', () => {
    const defaults = defaultsFromGenerator();
    const expected = {
      greeting: ['greeting: Hello, Ada!\n', 'greeting: Hello, Ada! | Hello, Grace!\n'],
      shapes: ['shapes: Circle with area 12.57\n', 'shapes: Rectangle with area 12.00\n'],
      palette: ['palette: yellow\n', 'palette: warm\n'],
      inventory: ['inventory: 6.50 total\n', 'inventory: apple, tea (total 24.50)\n'],
      orbit: ['orbit: apoapsis 7448100 m; period 5545 s\n', 'orbit: LEO apoapsis 6771000 m; period 5545 s\n'],
    };
    const env = { ...process.env, CARGO_TARGET_DIR: join(scratch, 'target-starters'), PYTHONPATH: fixtures };
    delete env.LD_PRELOAD;

    for (const [name, entry] of Object.entries(EXAMPLES)) {
      const base = example(name);
      const options = { ...defaults, ...entry.options };
      for (const [kind, source, output] of [
        ['default', base, expected[name][0]],
        ['experiment', experiment(name), expected[name][1]],
      ]) {
        const mainBody = selectStarterBody(source, name, options, defaults, base);
        assert.equal(typeof mainBody, 'string', `${name} ${kind} selects a catalog body`);
        const result = generateSource(source, name, options, mainBody);
        const crate = `${name}_${kind}_bindings`;
        const folder = unzip(crateZip(result.files, crate), crate);
        assert.equal(readFileSync(join(folder, 'src', 'main.rs'), 'utf8'), result.files['src/main.rs']);
        assert.equal(readFileSync(join(folder, `${name}.py`), 'utf8'), source);
        const run = spawnSync('cargo', ['run', '--quiet'], { cwd: folder, env, encoding: 'utf8' });
        assert.equal(run.status, 0, `${name} ${kind}: ${run.stderr}`);
        assert.equal(run.stdout, output, `${name} ${kind} binding output`);
      }
    }
  });

  // The README's build script, with this checkout's generator in place of the
  // published version, generates the same bindings at build time.
  it('builds the crate with the build script from its README', () => {
    const options = { generate_docs: false, call_builders: true, blocklist_names: ['tally'] };
    const result = generateSource(example('greeting'), 'greeting', options);
    const folder = unzip(crateZip(result.files, 'greeting_built'), 'greeting_built');
    const engine = resolve(here, '..', '..', '..', 'crates', 'pyo3_bindgen');
    writeFileSync(join(folder, 'build.rs'), `${fenced(result.files['README.md'], '```rust')}\n`);
    writeFileSync(
      join(folder, 'Cargo.toml'),
      `${result.files['Cargo.toml']}\n[build-dependencies]\npyo3_bindgen = { path = ${JSON.stringify(engine)} }\n`,
    );
    writeFileSync(
      join(folder, 'src', 'main.rs'),
      result.files['src/main.rs'].replace('include!("bindings.rs");', 'include!(concat!(env!("OUT_DIR"), "/bindings.rs"));'),
    );
    const run = spawnSync('cargo', ['run', '--quiet'], {
      cwd: folder,
      env: { ...process.env, CARGO_TARGET_DIR: join(scratch, 'target-build-rs') },
      encoding: 'utf8',
    });
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /^Python module ready: <module 'greeting'/);
    // Cargo 1.100 moved build-script output from `build/<package>-<hash>/out` to
    // `build/<package>/<hash>/out`, so search for the file instead of assuming a layout.
    const buildDir = join(scratch, 'target-build-rs', 'debug', 'build');
    const generatedFiles = readdirSync(buildDir, { recursive: true })
      .filter((entry) => entry.startsWith('greeting_bindings') && entry.endsWith(join('out', 'bindings.rs')))
      .map((entry) => join(buildDir, entry));
    assert.equal(generatedFiles.length, 1, `expected one generated bindings file under ${buildDir}`);
    const [generated] = generatedFiles;
    assert.equal(readFileSync(generated, 'utf8'), result.code);
  });
});
