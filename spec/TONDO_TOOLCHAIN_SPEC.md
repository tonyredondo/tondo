# Tondo Toolchain 0.1

**Estado:** borrador normativo en desarrollo; Tondo todavía no se ha publicado

**Especificación de lenguaje:** [Tondo 0.1](./TONDO_LANGUAGE_SPEC.md)

**Especificación de testing:** [Testing Tondo 0.1](./TONDO_TESTING_SPEC.md)

Esta especificación define la frontera de proyecto del toolchain: layout
convencional, `tondo.toml`, dependencias, `tondo.lock`, caché y comandos. No
modifica la sintaxis ni la semántica de un archivo `.to`.

Las palabras **debe**, **no debe**, **puede** y **error** son normativas.

## 1. Objetivos

1. **Convención antes que configuración.** Un programa no necesita manifiesto;
   `tondo.toml` solo nombra el paquete y sus dependencias.
2. **Builds reproducibles.** `tondo.lock` fija cada dependencia descargada por
   commit o por SHA-256. Con el lockfile y la caché, compilar no usa la red.
3. **Análisis cerrado.** Una vez resueltas las dependencias, el compilador
   recibe un conjunto fijo de archivos y no consulta red, reloj, entorno ni
   directorio actual.
4. **Una sola forma.** Cada dependencia se declara con una tabla en línea; nada
   repite fuentes, módulos ni versiones.

## 2. Proyectos

Un proyecto es un directorio. Los comandos lo reciben como argumento o con
`--project <dir>`; sin ninguno usan el directorio actual. La forma recomendada:

~~~text
app/
  src/
    main.to
    models/user.to
  tests/
    user_test.to
  libs/units/              # una dependencia local, si la hay
  tondo.toml               # opcional
  tondo.lock               # generado cuando hay dependencias descargadas
~~~

Reglas de descubrimiento, deterministas:

1. Si existe `src/`, el paquete son sus archivos `.to`, recursivamente,
   excepto `*_test.to` y los de otro target que el del build: uno que
   termina en `_linux.to`, `_macos.to` o `_unix.to` es del paquete solo al
   compilar para Linux, para macOS o para cualquiera de los dos, uno que
   termina en `_x64.to` o `_arm64.to` solo para esa arquitectura, y uno que
   termina en un sistema seguido de una arquitectura, como
   `_linux_arm64.to`, solo para ese target (6.8 del lenguaje).
2. Sin `src/`, el directorio debe contener `tondo.toml` o `main.to`, y el
   paquete son los `.to` de ese nivel, con las mismas excepciones.
3. Al buscar fuentes o pruebas se rechazan los enlaces simbólicos en la
   raíz correspondiente (`src/` o `tests/`), incluso si apuntan a otro
   directorio del paquete. Dentro del árbol se ignoran los enlaces, las
   entradas ocultas y los directorios `target/` y `vendor/`. Un script
   indicado por su ruta explícita puede seguir siendo un enlace.
4. Todos los archivos de un directorio forman un módulo. Su path es el nombre
   del paquete seguido de los directorios bajo la raíz de fuentes:
   `src/models/user.to` pertenece a `app.models`. Un directorio cuyo nombre no
   es un identificador no puede ser un módulo.
5. El archivo raíz es `main.to` de la raíz de fuentes o, sin él, el primero en
   orden de bytes UTF-8. Contiene `main` o el script del programa (6.6 y 20 de
   la especificación de lenguaje).
6. El nombre del paquete es `[package].name` o, sin él, el nombre del
   directorio, que entonces debe ser un identificador.

Un archivo `.to` suelto también es un programa, un script (20.3 del
lenguaje): se compila sin manifiesto, y no importa más que `std` y las
dependencias que él mismo declara, una por línea, en su cabecera:

~~~tondo
#!/usr/bin/env tondo
// tondo: dependency http = { git = "https://github.com/acme/http", tag = "v1.2.0" }
// tondo: dependency units = { path = "../libs/units" }

import http.client
~~~

- Cada línea es `// tondo: dependency <alias> = <fuente>`, con la fuente como
  en `[dependencies]` (sección 4) y un `path` relativo al directorio del
  script.
- Van en la cabecera, antes de la primera línea de código, entre el shebang,
  otros comentarios y líneas en blanco. Una más abajo, o en un archivo de un
  proyecto, cuyas dependencias van en `tondo.toml`, es `E0009`.
- El script es un paquete del nombre de su archivo, de versión `0.0.0`, y sus
  dependencias se resuelven, descargan y fijan como las de un proyecto. Su
  lockfile está a su lado, con su nombre y `.lock`: `deploy.to` fija las suyas
  en `deploy.to.lock`, con el formato de la sección 5. Se busca por la ruta
  del script, no por el directorio actual: un script con shebang que se
  ejecuta desde otro directorio usa el suyo.
- Si el lockfile de un script no se puede escribir, como el de uno instalado
  en un directorio de solo lectura, el toolchain lo dice en una línea de
  stderr y sigue con lo que ha resuelto: lo que el lockfile no fija se
  resuelve de nuevo la vez siguiente. El de un proyecto que no se puede
  escribir sigue siendo un error.
- Un script no tiene `[dev-dependencies]`, `[native]`, `[derive]`,
  generadores ni `[build]`. En su cabecera, `// tondo:` seguido de otra
  palabra que `dependency` o `allow` es un error del toolchain que dice que
  un script que la necesita es un proyecto, y cómo hacerlo: `tondo new
  <nombre>`, el script como su `src/main.to` y sus dependencias en su
  `tondo.toml`.
- `check`, `run`, `build`, el language server y `tondo mcp` resuelven un
  script del mismo modo.

## 3. `tondo.toml`

El manifiesto debe ser un archivo directo del paquete. No se admite un enlace
simbólico, aunque el destino esté dentro del paquete.

~~~toml
[package]
name = "app"
version = "1.2.0"
edition = "0.1"

[build]
cpu = "x86-64-v3"

[dependencies]
units = { path = "libs/units" }
http = { git = "https://github.com/acme/http", tag = "v1.2.0" }
zlib = { url = "https://example.com/zlib-1.0.tar.gz" }

[dev-dependencies]
fixtures = { path = "libs/fixtures" }

[native]
libraries = ["sqlite3", "static:z", "vendor/libpng.a", "vendor/libfoo.so"]

[derive]
Show = "derive/show.to"

[generators.protos]
program = "gen/protos.to"
inputs = ["proto/user.proto"]
outputs = ["proto.user"]
~~~

- `[package]` admite `name`, un identificador; `version`, un texto sin
  espacios, como `"1.2.0"`, que el programa da con `env.build()` (14.3.6 de
  la librería estándar) y que es `"0.0.0"` sin él; `edition`, cuyo único
  valor es `"0.1"`, el que se usa por defecto; y `systems`, los sistemas en
  que corre el paquete, `["linux"]`, `["macos"]` o los dos, que son los que
  admite sin ella (6.8 del lenguaje): compilarlo para otro es un error que
  los nombra, y `check` lo comprueba solo para ellos; y `architectures`, las
  arquitecturas, `["x64"]`, `["arm64"]` o las dos, del mismo modo. `tondo new`
  escribe `version = "0.1.0"`.
- `[build]` dice cómo se compila el programa. Sus claves son `cpu`, el
  nivel de procesador para el que se compila (7.8), que `--cpu` reemplaza, y
  `logpoints`, que con `false` compila sin el sitio de cada línea donde un
  logpoint escribe su llamada (7.5), como `--no-logpoints`, y `lifetimes`, que
  con `false` compila un build de release sin regiones (7.18), como
  `--no-lifetimes`.
  Solo cuenta el `[build]` del paquete raíz: el de una dependencia no se lee,
  porque decide el programa. `systems` y `architectures` siguen en
  `[package]`: dicen qué admite el paquete, no cómo se compila.
- `[dependencies]` asocia a cada alias su fuente (sección 4).
- `[source]`, con `url`, dice cómo enlazar una línea en un host propio (7.5).
- `[dev-dependencies]` declara del mismo modo las dependencias que solo usan
  las pruebas del proyecto (5.5 de la especificación de testing): los
  archivos `_test.to` y los de `tests/` las importan, el programa no, y
  importarlas desde él produce `E1008`. Un alias no puede estar en las dos
  tablas. Las dev-dependencies de una dependencia no se descargan, y un build
  del programa no carga los paquetes a los que solo llegan las pruebas.
- `[native]` admite `libraries`: las librerías de C que el ejecutable enlaza
  además de la del sistema, para las funciones que declaran sus `extern fn`
  (16.16 del lenguaje). El programa enlaza las de todos sus paquetes:
  - un nombre, `"sqlite3"`, se enlaza de forma dinámica desde las rutas de
    librerías del sistema (`-lsqlite3`);
  - `"static:z"` enlaza de forma estática `libz.a` de esas rutas;
  - un archivo, relativo al `tondo.toml`: uno `.a` se enlaza de forma
    estática, y uno `.so` o `.dylib` de forma dinámica, con su directorio en
    la ruta de búsqueda del ejecutable para que lo encuentre al arrancar.

  Una librería estática no arrastra las suyas: el proyecto lista también las
  que necesita.
- `[derive]` asocia a cada trait que declara el paquete el archivo de su
  provider, relativo al `tondo.toml` (27.3 del lenguaje). Solo el paquete que
  declara un trait puede dar su provider.
- `[generators.<nombre>]` declara un generador (27.5 del lenguaje): `program`,
  su archivo; `inputs`, los archivos que recibe como valores; `outputs`, los
  módulos que produce dentro del paquete (`"proto.user"`); y opcionalmente
  `roots`, las declaraciones públicas que puede consultar
  (`"models.User"`, el tipo `User` del módulo `app.models`), y `limits`, una tabla en línea con `steps`, `memory`
  (bytes) y `output` (bytes de fuente), cada uno un número positivo en un
  string: `limits = { steps = "1000000" }`. Los archivos son relativos al
  `tondo.toml`. Son nombres dentro del paquete, sin partes vacías, `.` ni
  `..`, y se leen bajo su directorio, sin seguir un enlace que salga de él;
  otro nombre es un error del manifiesto.
- Toda otra tabla o clave es error, igual que una clave fuera de tabla. El
  manifiesto de 0.1 no declara target, perfil de host ni capacidades: solo
  existe el perfil `hosted`, con todas ellas (20.11 del lenguaje).

El archivo usa el subconjunto de TOML de tablas, strings, enteros, tablas en
línea de strings y arrays en una línea.

## 4. Dependencias

### 4.1 Fuentes

Cada dependencia es una tabla en línea con exactamente una fuente:

| Fuente | Forma | Qué fija `tondo.lock` |
|---|---|---|
| Directorio local | `{ path = "libs/units" }` | Nada: se lee el directorio tal como está. |
| Repositorio git | `{ git = "<url>", tag = "v1.2.0" }`, o `branch = "main"`, o `rev = "<commit>"`; sin ninguno, la rama por defecto | El commit. |
| Archivo HTTP | `{ url = "<url>" }`, con `sha256 = "<hex>"` según el protocolo y el lockfile | El SHA-256 del archivo. |

- `path` es relativo al directorio del `tondo.toml` que lo declara.
- `git` acepta una dirección `https://`, `http://`, `ssh://`, `git://` o
  `file://`, la forma `usuario@host:ruta` de SSH, o la ruta de un repositorio
  de esta máquina. No acepta una que `git` alcanza con otro programa, como
  `ext::…` o `s3://…`. `url` acepta `https://`, `http://` y `file://`.
  Un archivo solo se puede redirigir a `https://`. Git no sigue
  redirecciones HTTP.
- Antes de descargar por `http://` se exige el `sha256` del archivo o,
  para Git, el commit completo en `rev` (40 o 64 dígitos hexadecimales).
  Para `git://` se exige también el commit completo. Sirve la identidad
  que ya fija `tondo.lock` para esa fuente mientras no se esté actualizando
  esa dependencia. Si se declaran ambas, deben coincidir. Sin una identidad
  previa no se ejecuta el programa de descarga.
- Una dirección, un tag, una rama o una revisión no están vacíos, no empiezan
  por `-` ni contienen caracteres de control: otra cosa es un error en su
  línea, antes de ejecutar ningún programa.
- `tag`, `branch` y `rev` se excluyen entre sí.
- `url` acepta `.tar`, `.tar.gz`, `.tgz`, `.tar.bz2`, `.tar.xz` y `.zip`. Si el
  archivo contiene un único directorio, ese directorio es el paquete; así
  funcionan los archivos de versión de GitHub
  (`https://github.com/acme/http/archive/refs/tags/v1.2.0.tar.gz`). Con
  `sha256`, el contenido descargado debe coincidir.

Una dependencia es un paquete con las reglas de la sección 2: su propio
`tondo.toml`, sus módulos y sus dependencias. Su `main` o su script no se
ejecutan; sus sentencias de nivel superior producen `E1804`.

### 4.2 Alias e imports

La clave de cada dependencia es su alias local: un identificador distinto de
`std` y del nombre del propio paquete. El primer segmento de un import nombra el
propio paquete, un alias o `std`:

~~~tondo
import app.models     // un módulo de este paquete
import http           // el módulo raíz de la dependencia `http`
import http.client    // el módulo `client` de esa dependencia
~~~

Otro primer segmento produce `E1008`. Solo las declaraciones `pub` de otro
paquete son visibles (7.5). Las dependencias de una dependencia no son
visibles: un paquete importa únicamente lo que declara.

### 4.3 Identidad y grafo

Cada paquete se identifica por su origen resuelto: el directorio local, el
commit o el SHA-256. Dos dependencias que resuelven al mismo origen son el mismo
paquete; dos orígenes distintos son paquetes distintos aunque compartan nombre,
y sus tipos son distintos (6.7). Las dependencias no pueden formar un ciclo.

## 5. `tondo.lock`

Tanto `tondo.lock` como el archivo de bloqueo de un script deben ser archivos
directos. Se rechazan los enlaces simbólicos al leer y al escribir, incluso
si apuntan al mismo directorio.

~~~toml
# Generated by tondo: the exact version of each fetched dependency.
# Commit it; `tondo update` changes it.
version = 1

[[package]]
source = "git+https://github.com/acme/http?tag=v1.2.0"
commit = "9fceb02d0ae598e95dc970b74767f19372d61af8"

[[package]]
source = "https://example.com/zlib-1.0.tar.gz"
sha256 = "5b833887a4dc1fa6504a356e56aa12cfd4cce098f03e153f8c09c3961d1e9380"
~~~

- Existe en la raíz del proyecto, o al lado del script (sección 2), y
  registra todas las dependencias
  descargadas del grafo, también las transitivas. Las dependencias por `path`
  no se registran.
- `source` identifica la declaración: la URL de git con su referencia, o la URL
  del archivo. Las entradas se ordenan por `source`.
- Al compilar, una fuente presente en el lockfile usa exactamente su commit o su
  SHA-256, aunque el tag o la rama remotos hayan cambiado. Una fuente nueva o
  modificada en `tondo.toml` se resuelve y se añade, y las entradas que ya no se
  alcanzan se eliminan. El toolchain reescribe el archivo solo cuando cambia.
- `tondo update` resuelve de nuevo todas las dependencias; `tondo update http`
  solo la indicada.
- Si una descarga no coincide con el SHA-256 fijado o declarado, el build
  falla; nunca acepta otro contenido en silencio.

## 6. Caché y descarga

Las dependencias descargadas se guardan en la caché del usuario
(`$XDG_CACHE_HOME/tondo`, o `~/.cache/tondo`): los repositorios en `git/` y el
contenido de cada commit o archivo en `deps/`, nombrado por su commit o SHA-256.
Una variable vacía o que no da una ruta absoluta no cuenta: ni `XDG_CACHE_HOME`,
ni `HOME`, ni la del directorio temporal, que se usa si falta `HOME`. Si ni
`XDG_CACHE_HOME` ni `HOME` dan una ruta absoluta, la caché es un directorio
propio del usuario en el temporal, que nadie más puede leer ni escribir; el que
no lo es no se usa, y se hace otro. El contenido de la caché no se modifica
después de crearse, y cada entrada aparece con un rename atómico.

La caché guarda también lo que un build puede volver a hacer: el runtime del
compilador, y los ejecutables de `run`, de las pruebas y de los providers y
generadores, en `run/`, `test/` y `meta/`, por el compilador y los archivos
que el build lee: sus fuentes y manifiestos, providers, generadores y sus
inputs, y los archivos que embebe (14.27 de la librería estándar). Usar su
runtime lo marca; al escribirlo, un compilador borra los de otras versiones
que ningún build ha usado en un día, así que dos versiones a la vez, como la
del editor y la de la terminal, no se quitan el runtime la una a la otra. Una
entrada de esos directorios que nadie usa en 30 días se borra, y de un mismo
programa, o proyecto en `test/`, compilado del mismo modo (debug, live,
estático, para otro target o para otro nivel de procesador), un build nuevo
deja solo el anterior más
reciente: editar un programa no llena la caché con cada versión suya.
Además, una vez al día, mientras lo que guardan juntos `run/`, `test/` y
`meta/` pasa de un límite, se borra la entrada que hace más que nadie usa:
10 GB, o lo que dé `TONDO_CACHE_LIMIT`, en bytes o con unidad, como `40G` o
`500M`. Las dependencias descargadas y el runtime no cuentan: lo demás, un
build lo vuelve a hacer.

De ese directorio solo se borra lo que tiene un nombre de los que la caché da,
como el hash de un build o un commit, también por su edad, por el límite o con
`tondo clean`; lo demás es de quien lo puso, y se queda.

Por cada paquete que descarga, el toolchain escribe una línea en stderr,
`fetching http: git https://github.com/acme/http, tag v1.2.0`; con el
lockfile y la caché completos no escribe nada.

Para descargar, el toolchain usa `git`, `curl`, `tar` y `unzip` del sistema.
Si falta una herramienta, el error lo dice. Con `tondo.lock` y la caché
completos no se ejecuta ninguna.

## 7. Comandos

~~~text
tondo run [<project>|<file.to>] [--link <library>]... [--static] [--debug | --live | --watch] [--target <target>] [--cpu <level>] [--no-logpoints] [--no-lifetimes] [--diagnostic-format human|json] [-- <argument>...]
tondo build [<project>|<file.to>] [--output <path>] [--link <library>]... [--static] [--strip] [--debug | --live] [--target <target>] [--cpu <level>] [--no-logpoints] [--no-lifetimes] [--diagnostic-format human|json] [--json]
tondo build --library [<project>|<file.to>] [--output <dir>] [--debug] [--cpu <level>] [--no-logpoints] [--no-lifetimes] [--json]
tondo check [<project>|<file.to>] [--library] [--json]
tondo expand [<project>|<file.to>] [--json]
tondo fmt [--check | -c | --compact] [--recursive | -r] [--json] <file.to|directory>...
tondo api [<module>|<module>.<declaration>|<file.to>] [--private] [--list] [--project <dir>] [--json]
tondo api --search <palabras> [--project <dir>] [--json]
tondo graph [<project>|<dir>|<file.to>] [--packages | --files] [--module <module> [--reverse]] [--json | --dot | --mermaid]
tondo optimizations [<project>|<file.to>] [--tests] [--function <name>] [--kind <kind>] [--cpu <level>] [--against <revision> | --compiler <tondo|revision>] [--json]
tondo asm [<project>|<file.to>] [--tests] <function>|--all [--clif] [--rules] [--cpu <level>] [--no-logpoints] [--no-lifetimes] [--against <revision> | --compiler <tondo|revision>] [--json]
tondo asm --runtime <function>|--all [--compiler <tondo|revision>] [--json]
tondo compiler <tondo|revision> [--json]
tondo guide [<topic>] [--list] [--skill] [--json]
tondo update [<project>] [<dependency>...] [--json]
tondo new <name> [--json]
tondo init [<dir>] [--name <name>] [--json]
tondo add <alias> --path <dir> | --git <url> [--tag <tag> | --branch <branch> | --rev <commit>] | --url <url> [--sha256 <hash>] [--dev] [--project <dir>] [--json]
tondo remove <alias> [--project <dir>] [--json]
tondo fix [<project>|<file.to>] [--library] [--json]
tondo explain [<code>] [--json]
tondo clean [--all | --list] [--json]
tondo bind [<header.h>...] [--package <name>] [--library <library>]... [--project <dir>] [--output <file.to>] [--included] [--fails <file>] [--id <interface>=<GUID>]... [-I <dir>] [-D <name[=value]>] [--json]
tondo test [<project>] [--static] [--debug] [--library] [--target <target>] [--cpu <level>] [--no-logpoints] [--no-lifetimes] [--watch] [--coverage] [--bench [--bench-time <seconds>]] [--fuzz [--fuzz-time <seconds>]] [--test-format human|json|events] [--json] [--diagnostic-format human|json]
tondo doc-test [--edition 0.1] <markdown>
tondo target pack [<dir>] [--json]
tondo lsp
tondo mcp
tondo setup [--vsix <file>] [--json]
tondo ps [--json]
tondo counters <pid|name> [--interval <seconds>] [--count <n>] [--json]
tondo trace <pid|name> [--duration <seconds>] [--output <path>] [--json]
tondo trace [--duration <seconds>] [--output <path>] [--json] -- <program> [<argument>...]
tondo profile <pid|name> [--cpu | --instructions | --memory | --tasks] [--duration <seconds>] [--output <path>] [--json]
tondo profile [--cpu | --instructions | --memory | --tasks] [--duration <seconds>] [--output <path>] [--json] -- <program> [<argument>...]
tondo profile show <profile> [--top <n>] [--lines | --asm [<function>]] [--sample <type>] [--html <path>] [--json]
tondo dump <pid|name> [--output <path>] [--json]
tondo dump read <file> [tasks | task <id> | locals [<task> [<frame>]] | print <path> [<task> [<frame>]]
                       | heap | objects | object <address>] [--json]
tondo dump diff <file> <file> [--json]
tondo dump plugin <lldb|gdb> [--json]
tondo debug [--json] [--live] <file.to|project|executable|pid|name> [-- <argument>...]
tondo debug [--json] --test <id> [<project>]
tondo dap
tondo reload <pid|name> [--json]
tondo completions bash|zsh|fish
tondo help [<group> | <command> | --all]
tondo version [--json]
~~~

- `run` compila, guarda el ejecutable en la caché y lo ejecuta; `build` escribe
  el ejecutable; `check` solo informa diagnósticos, en JSON con `--json`
  (sección 7.12 y 22.3 del lenguaje).
  `check` no pide `main`: un paquete de solo declaraciones, como una librería
  de la que otros dependen, se comprueba sin `E1806`, que dan `run` y `build`.
  `check` de un proyecto comprueba también sus tests, los `_test.to` y los de
  `tests/`, cuando su código no tiene errores, como los ve un editor: da lo
  que dicen ellos solos, en sus archivos.
- `--link` enlaza una librería de C más, por nombre o archivo como en
  `[native] libraries`; un archivo suelto, que no tiene `tondo.toml`, la usa
  para sus `extern fn`.
- El toolchain enlaza el ejecutable él mismo, sin compilador de C ni paquetes
  de desarrollo: en Linux con las librerías compartidas que el sistema tiene
  para ejecutar programas, por el nombre con que se cargan (`libc.so.6`,
  `libsqlite3.so.0`), y en macOS con `libSystem`, los frameworks y las
  `.dylib` instaladas. El ejecutable es independiente de posición. Con la
  variable `TONDO_CC`, enlaza el compilador de C que nombra.
- `--static` da en Linux un ejecutable estático, con musl, que no carga
  librerías compartidas: las de `[native] libraries` y `--link` son
  estáticas, `"static:z"` o un archivo `.a`. En macOS es error. Un `tondo` para
  musl en un sistema sin musl, como uno con una glibc antigua, construye así
  siempre.
- `--strip` deja fuera del ejecutable la tabla de símbolos. Las trazas de
  Tondo no la usan; los depuradores y profilers externos, sí.
- `--debug` compila un build de depuración para `tondo debug` (sección 7.6),
  y `--live` uno vivo, cuyo código cambia mientras corre; `--watch` lo
  cambia cuando cambian sus archivos (sección 7.10).
- `--library` compila, comprueba o prueba una librería para C, sin `main`
  (sección 7.7).
- `--target` compila para otra máquina, y `target pack` escribe lo que otra
  máquina necesita para compilar para esta (sección 7.8).
- `expand` muestra, con su formato canónico, el `impl` que dio el provider de
  cada `derive` (27.3 del lenguaje), y dónde está el `derive`.
- `fmt` acepta archivos y directorios en el orden indicado. De cada directorio
  toma, por orden de ruta, los archivos regulares `.to` que contiene
  directamente, incluidos los de pruebas. Con `--recursive` o `-r` incluye los
  subdirectorios. Al recorrer un directorio omite los nombres que empiezan por
  punto, los enlaces simbólicos y los directorios `target` y `vendor`. Aplica
  el formato canónico (21) a cada archivo y nombra los que cambió. Con
  `--check` o `-c` no escribe y falla si alguno no lo cumple. `--compact`
  escribe en stdout, sin modificar los archivos, la forma compacta de cada uno:
  los mismos tokens, comentarios incluidos, sin sangría, con
  espacios solo donde dos tokens se unirían y una línea por línea lógica, sin
  la que sigue a `{`. Es Tondo válido, para dar código a un modelo con unos
  15 % menos de tokens; `fmt` lo devuelve a la forma canónica.
- `api` muestra las declaraciones de un módulo con su documentación y sin
  cuerpos (sección 7.2).
- `graph` muestra de qué está hecho un programa: sus paquetes, sus módulos
  con sus archivos y lo que importa cada uno (sección 7.11).
- `optimizations` dice qué hace un build de release con el código del
  programa: lo que inlinea, lo que hace sin el heap y las comprobaciones que
  quita y las que deja (sección 7.18); `asm`, el código máquina de una
  función (sección 7.19).
- `explain` dice qué significa el código de un error, un warning o un pánico
  (sección 7.13); `new`, `init`, `add`, `remove`, `fix` y `clean` hacen un
  proyecto, cambian sus dependencias, aplican las reparaciones seguras y
  vacían la caché (sección 7.14).
- `guide` enseña Tondo a personas y a modelos (sección 7.3).
- `bind` escribe un módulo con las declaraciones de C de unos headers, de un
  paquete del sistema o de una librería (sección 7.1) y, en un proyecto, añade
  cada librería a `[native] libraries`.
- `test` sigue la [especificación de testing](./TONDO_TESTING_SPEC.md).
- `lsp` sirve a un editor (sección 7.4), y `mcp`, a un agente; `setup`
  prepara los agentes y los editores (sección 7.9).
- `ps`, `counters`, `trace` y `dump` observan los programas en ejecución
  (sección 7.5), y `profile` dice dónde gastan su tiempo y su memoria
  (sección 7.15); `debug` depura uno, y `dap` hace lo mismo para un editor
  (sección 7.6).
- `help` lista los comandos por grupos, según para qué son (escribir,
  probar, aprender, proyectos, observar, depurar, rendimiento y
  herramientas), cada grupo con los suyos; `help <grupo>` dice qué hace cada
  comando del grupo, en una línea; `help <comando>` y `<comando> --help`
  muestran su uso, y `help --all` el de todos. Ningún grupo se llama como un
  comando; `completions` escribe el script que completa los comandos y sus opciones en
  `bash`, `zsh` o `fish`; `version` dice la versión, el target y el backend.
- Con `--json`, un comando escribe su resultado como un objeto JSON, y
  `--diagnostic-format json` da los diagnósticos de lo que compila como JSON
  (sección 7.12).
- Estado de salida: `0` éxito; `1` diagnósticos de error o fallo de formato; `2`
  uso incorrecto, que muestra el uso del comando; `3` error del toolchain
  (sección 9). `run` devuelve el estado del programa, y `test`, `4` si se
  interrumpe (7.10 de la especificación de testing).

### 7.1 `tondo bind`

`tondo bind` expande los headers con el preprocesador de C del sistema
(`cc -E`, con los `-I` y `-D` dados) y escribe, en formato canónico, un módulo
del proyecto: `src/<nombre>/<nombre>.to` por el primer header, u `--output`.
El módulo declara, como `pub`, lo que declaran los headers y los de su
directorio que incluyen directamente; con `--included`, también todos los que
incluyen, de cualquier directorio, como los de un sistema guardan sus números
en otros (`bits/`, `asm-generic/`):

| C | Tondo |
|---|---|
| función | `extern fn`, con `@symbol` si su símbolo difiere |
| `struct` | `extern type`, opaco si no tiene cuerpo |
| `union` | `@union extern type` |
| `struct` con bit fields | `extern type` con cada grupo de bit fields como sus bytes, y un método para leer y otro para escribir cada uno |
| `typedef` | `alias` |
| `enum` | `alias` de `ffi.CInt`, o de `ffi.CUInt` si un valor pasa de los de `int` y ninguno es negativo, y una constante por enumerador |
| macro de un número o un texto | `const` |
| macro de un puntero | `const` de valor `none` si es `NULL`; si no, una función que lo construye |
| macro con parámetros que llama a una función | una función `unsafe` que la llama, con los tipos de sus parámetros |
| `va_list` como parámetro | `Pointer[ffi.VaList]` |
| interfaz de C: `struct` cuyo único campo es `lpVtbl`, puntero a un `struct` de punteros a funciones que reciben el objeto primero | `trait` con `@ffi.Interface` (16.16 del lenguaje) |
| `HRESULT`, `GUID`, `IID`, `CLSID` | `ffi.HResult`, `ffi.Guid` |

Una interfaz de C es como MIDL la escribe para C, y un header de MIDL leído
como C toma esa rama sin `-D CINTERFACE`. Sus métodos son las entradas de su
tabla, en orden, con el objeto como `self`, tras las de la interfaz que
extiende: la interfaz del módulo cuyos métodos empiezan los suyos, la más
larga, o `ffi.Unknown` por `QueryInterface`, `AddRef` y `Release`. Un puntero
a un objeto de una interfaz es `Pointer[ffi.Void]?`, que `NombreObject.of`
llama. El `id` de una interfaz sale del texto de los headers que lee:
`MIDL_INTERFACE("...")` delante de su nombre, en la rama de C++, o
`DEFINE_GUID(IID_Nombre, ...)` y `MIDL_DEFINE_GUID(IID, IID_Nombre, ...)`; o
de `--id Nombre=<GUID>`, que se puede repetir. Una interfaz que llega a
`ffi.Unknown` sin `id`, o que extiende una que no se escribe, queda fuera del
módulo con el porqué, que nombra `--id` primero. Cada método que da
`ffi.HResult` tiene un cuerpo que da `ffi.HResult.NotImplemented`, el
`E_NOTIMPL` de COM: un tipo de Tondo implementa solo los que le importan, y
llamar a un objeto que hizo C no cambia, porque va por su tabla. Un método
que da otra cosa no tiene cuerpo.

`--fails <file>` nombra, una por línea y con `#` para comentarios, las
funciones que fallan dando -1 o un puntero nulo con el número de error del
sistema: se declaran `T ! os.Errno` (16.16 del lenguaje), con el puntero ya no
opcional, porque el nulo es su fallo. Una de la lista que da otro tipo queda
fuera del módulo, con el porqué.

Los nombres de C se conservan; uno que es palabra reservada o nombre del
prelude de Tondo recibe `_` al final, y un parámetro de un nombre que el
header reserva para sí, `__fd`, se escribe sin `__`, `fd`. Un `typedef` de un nombre que el header
reserva para sí, como `__pid_t`, no se escribe: donde se usa, se escribe lo que
nombra. Un puntero es opcional, porque C puede
pasar `NULL`; `const char*` es `ffi.CString?`. Un tipo de otro header se
resuelve a lo que nombra, y un struct que solo se alcanza por puntero es
opaco. Lo que no tiene forma en Tondo, como `long double` o una macro que no es
un valor ni una llamada, se lista al final del módulo en un comentario.
El módulo se regenera con el mismo comando que muestra su primera línea, que
empieza por `// Generated by \`tondo bind`: por ella sus nombres, los de C, no
se diagnostican (5.4 del lenguaje).

Sin headers, `bind` los busca:

- `--package <name>` pregunta a `pkg-config` por los headers del paquete
  (`<name>.h` o `<name>/<name>.h` en su `includedir`), sus flags de C y sus
  librerías, que pasan a `[native] libraries`. Si `pkg-config` no lo conoce,
  usa `lib<name>` de las rutas de librerías del sistema como un `--library`.
- `--library <archivo>` lee la información de depuración (DWARF) de la
  librería, o de su `.dSYM` en macOS: las funciones que exporta, con los tipos
  que alcanzan, y las constantes de sus `enum`. No tiene macros, así que no hay
  otras constantes.
- Si nada de eso da declaraciones, es un error que pide el header.

### 7.2 `tondo api`

`tondo api` muestra lo que se puede llamar de un módulo sin leer su
implementación: sus declaraciones públicas, con los comentarios de
documentación y sin los cuerpos de funciones ni tests.

~~~text
$ tondo api std.csv
pub fn rows(input: io.Reader, separator: Char = ','): Rows
...
$ tondo api app.models
$ tondo api std.http.Client
$ tondo api --search base64
$ tondo api --list
~~~

- El argumento es un módulo de la stdlib (`std.http`, `std.fs`), `prelude`
  (los métodos de los tipos intrínsecos), un módulo del proyecto o de sus
  dependencias (`app.models`, `shapes`) o un archivo `.to`. Sin argumento,
  muestra todos los módulos del paquete, cada uno tras `// module nombre`.
  `--list` nombra los módulos disponibles.
- Un módulo de la stdlib empieza por lo que es y un ejemplo de su uso, un
  programa completo que un test compila, como cada ejemplo de los `///` de
  sus declaraciones; con `--json`, `summary` y `example`. Cada tipo público
  de la stdlib (record, enum, trait, alias o contexto) lleva en sus `///` un
  ejemplo así, y un test falla si a uno le falta.
- Con una declaración de un módulo, `std.http.Client`, `std.json.encode` o
  `String`, del preludio, muestra solo ella y lo que le pertenece: los
  métodos y los `impl` de un tipo, o un método por su nombre, `Client.get`.
  Un módulo de la stdlib se nombra también sin `std.`, como lo escriben el
  compilador y sus errores (`http.Client`), salvo que el proyecto tenga un
  módulo de ese nombre.
- Un módulo de la stdlib con declaraciones de C que escribe `tondo bind`, como
  `std.os.linux` (14.45 de la librería estándar), muestra lo escrito en
  Tondo: las de C, miles y distintas por target, se muestran por su nombre,
  `tondo api std.os.linux.epoll_create1`, y `--search` las encuentra. Un
  módulo de otro sistema, como `std.os.linux` en macOS, muestra lo de ese
  sistema en la arquitectura de esta máquina.
- `--search` busca las palabras en los nombres y la documentación de las
  declaraciones de la stdlib, el proyecto y sus dependencias, primero las que
  se llaman así, y da cada una con su módulo, su declaración y la primera
  frase de su documentación, y al final cómo ver una con su ejemplo; con
  `--json`, `matches`.
- El error de un nombre que un módulo no declara propone el parecido que
  declara, con su reparación, o nombra el `tondo api` del módulo; el de un
  método que no existe en un tipo del preludio o de la stdlib, sin uno
  parecido, nombra el `tondo api` del tipo.
- Un record con campos privados muestra los públicos, con su valor por
  defecto si lo tienen, y `// private fields`, o `// private fields, each
  with a default` si todos los privados tienen uno, que es cuando otro módulo
  puede construirlo con un literal; de los privados no muestra ni nombre ni
  valor. Un trait muestra las firmas de sus métodos, y termina en `{ ... }`
  la de uno con cuerpo, que un `impl` puede omitir. Un `impl` muestra su
  cabecera. `--private` muestra también lo privado, para quien trabaja dentro
  del paquete.
- Un import con otro nombre se escribe con el del módulo: `io.Reader`, no
  `__io.Reader`.
- Los módulos de la stdlib que implementa el compilador tienen sus
  declaraciones escritas en `std/api` del toolchain.
- Escribe solo en stdout, no compila y no modifica nada; con un módulo que no
  existe es un error del toolchain (estado 3).

### 7.3 `tondo guide`

`tondo guide` es una guía de Tondo que viaja con el toolchain, para quien lo
aprende y para un modelo que lo escribe: el lenguaje, la stdlib y los
comandos, un tema cada vez para leer solo lo necesario.

- Sin argumento muestra la visión general: un programa, las reglas que más
  difieren de otros lenguajes, los comandos, cómo trabajar como agente
  (`tondo api`, `tondo check --json`, `tondo fmt --compact`) y la lista de
  temas. `tondo guide <tema>` muestra uno (`syntax`, `types`, `errors`,
  `collections`, `text`, `tasks`, `projects`, `testing`, `stdlib`, `http`,
  `templates`, `databases`, `meta`, `ffi`, `cli`, `mcp`, `pitfalls`) y
  `--list` los nombra.
- `cli` recorre cada comando de `tondo` y `mcp` cada herramienta de `tondo
  mcp`: un test comprueba que no falta ninguno.
- `pitfalls` reúne los errores que traen otros lenguajes, cada uno con el
  diagnóstico que produce y su arreglo.
- `--skill` da la visión general como skill de un agente, un `SKILL.md` con
  su cabecera: `tondo guide --skill > .claude/skills/tondo/SKILL.md`.
- Cada ejemplo de la guía compila con el toolchain que la lleva, y cada
  ejemplo de un error falla con el código que nombra: un test lo comprueba.

### 7.4 `tondo lsp`

`tondo lsp` es un servidor del Language Server Protocol 3.18 por la entrada y
la salida estándar, que el editor arranca, salvo lo que el protocolo dice de los
notebooks, que Tondo no tiene. Cada respuesta se ajusta a lo que el editor dijo en
`initialize` que admite: texto sin marcado, sin snippets o símbolos planos. Una
petición que el editor cancela antes de su turno no se hace, la que ya corre se corta
entre proyecto y proyecto, y una de un documento entero con un cambio detrás responde
`ContentModified`. Una lista larga va en partes si el editor dio `partialResultToken`. Los cambios llegan por partes,
y las carpetas, los archivos que el editor crea, borra o renombra y la configuración
(`tondo.lsp`: `inlayHints`, `codeLenses`, `formatOnSave`) se siguen mientras corre.
El servidor aplica sus refactors con `workspace/applyEdit`, pide al editor que vuelva
a pedir lo que muestra cuando cambia bajo él, y tras un test que falla ofrece abrir
el lugar del fallo (`window/showMessageRequest`, `window/showDocument`). Lo que pesa
de una lista queda fuera hasta que el editor lo pide (`.../resolve`), y los diagnósticos
y los tokens semánticos dicen solo lo que cambió (`workspace/diagnostic`,
`textDocument/semanticTokens/full/delta`). `textDocument/moniker` da un nombre que vale
entre proyectos, `textDocument/inlineCompletion` la única compleción que sigue a lo
escrito, y con `virtualStandardLibrary` en `initializationOptions` los módulos de la
stdlib son documentos `tondo-std:` que el servidor da (`workspace/textDocumentContent`)
en lugar de su copia en disco. Cada análisis dice lo que tardó en `telemetry/event`, que
solo llega al editor. `workspace/textDocumentContent/refresh` no se envía nunca: esos
documentos no cambian mientras el servidor corre. Analiza el proyecto de cada archivo
abierto como su build de tests, para incluir los archivos de tests, o el
archivo solo si no está en un proyecto, con el texto que el editor tiene aunque
no esté guardado. Tras un cambio, cuando la escritura se detiene, analiza de
nuevo y publica los diagnósticos de cada archivo, los mismos de `check`.

- Hover: el tipo de una variable o un parámetro, la cabecera de una función o
  un campo, la declaración de un tipo, y la documentación `///`; de la lectura
  de un contexto (`Trace.span`, 11.16 del lenguaje), además, los `with` de la
  función que le dan valor antes de ese punto, o que vale lo que hereda; de una
  anotación del programa (`@binding.Check(...)`, 27.13 del lenguaje), su
  declaración y su documentación; de lo que implementa el runtime, como
  `text.length()` o `console.println`, lo que muestra `tondo api`; de un
  módulo de la stdlib o su import, lo que es y su ejemplo.
- Sobre `fn`, `return`, `fail` o un `?`, cada lugar por el que sale la
  función: sus `return`, `fail` y `?`, no los de sus closures.
- Las apariciones en el archivo de lo que está bajo el cursor, y los símbolos
  del proyecto y de la stdlib cuyo nombre es lo que se busca, empieza por
  ello, lo contiene o tiene sus letras en orden (`hRq` para
  `handleRequest`), en ese orden, los de la stdlib con su módulo, en su
  copia de la caché.
- La firma de la llamada que se escribe, con su documentación y el argumento
  en que está el cursor.
- El tipo de cada variable y cada parámetro de un closure declarados sin
  escribirlo, el parámetro al que va cada argumento que no lo nombra ni es
  ya su nombre, y el tipo de cada línea de una cadena de llamadas escrita en
  varias (la que sigue empieza por `.`), como pistas en línea.
- `tondo api` deja fuera los módulos `internal` de las dependencias: no son API. De un
  módulo `internal`, `--diff` compara solo los tipos que una firma pública da a quien la
  usa. `tondo api --diff <commit>` dice qué perdió, qué cambió y qué ganó la API pública
  desde ese commit. Rompe a quien la usa, y hace que termine con 1, lo que se quita y lo
  que cambia de forma, también un valor por defecto o el cuerpo de un método de trait que
  se pierden. No rompe, y se da como cambiado, un valor por defecto o un cuerpo que se
  añaden, ni otro valor de un valor por defecto o de una constante: quien la usa compila
  igual, aunque su programa puede hacer otra cosa. Tampoco rompe otro orden de campos, de
  casos o de métodos, salvo donde el orden cuenta, como en una anotación, un tipo o una
  interfaz de C o un contrato de plugin; ni una restricción sin argumentos que una función
  deja de pedir, ni lo que un tipo pasa a poder hacer o un resultado `impl` a prometer, si
  no hace ambigua una llamada; ni un `Encode`, `Decode` o `Display` propio para todas las
  instancias de su tipo que se quita donde el compilador escribe el suyo. Un comentario o
  el reparto en líneas no es un cambio. El editor lo marca en el código con *Show What
  Breaks the API*.
- `tondo check --unreached` da el código propio que ni `main` ni un test alcanzan, por lo
  que nombran: en una librería lo `pub` lo alcanzan otros, los métodos de un `impl` su
  trait, y lo anotado quien lee las anotaciones. Es una pista en el editor (`H1002`).
- Escribir un `if` con `else` como un `match` de su condición, y al revés
  (`tondo.ifMatch`), y extraer un número o una cadena seleccionados a una constante
  antes de su función.
- El nombre de una variable o un parámetro se edita a la vez en toda su función
  (`textDocument/linkedEditingRange`). Un cliente que prefiere pedir los diagnósticos
  a recibirlos lo dice con `pullDiagnostics` en `initializationOptions`, y entonces
  `textDocument/diagnostic` los da y no se publican.
- `tondo dap` da en hexadecimal los números de lo que muestra si el editor lo pide
  (`format.hex`).
- Sobre una función, el editor ofrece cambiar su firma: la lista de parámetros
  se reordena, se recorta y se amplía, con `limit: Int = 10` para lo que pasan
  sus llamadas (`tondo.signature`); sobre una función, tipo, enum o constante,
  moverla a otro módulo del proyecto con los imports que lleve, y lo que la nombra
  la sigue (`tondo.moveTo`); y sobre una llamada a una función de una expresión,
  escribir esa expresión con sus argumentos; sobre una función, agrupar varios
  parámetros en un tipo nuevo, escrito antes de ella como `Punto: x, y`, y sus
  llamadas pasan ese tipo (`tondo.group`); sobre un método, hacer un trait de varios
  métodos del tipo, escrito como `Forma: area, nombre`, con un `impl` que los llama,
  ya que las llamadas sobre el tipo van a sus métodos (`tondo.trait`); convertir una
  función en método de su primer parámetro y un método en función, con sus llamadas
  (`tondo.toMethod`, `tondo.toFunction`); escribir un `alias` donde se usa y quitarlo
  (`tondo.inlineAlias`); y sobre una función, tipo, enum o constante que nada usa,
  borrarla con los comentarios de encima. Todo se
  comprueba analizando el programa como quedaría: lo que no compila se rechaza
  con su error. Al pasar sobre una función, el hover dice cómo puede fallar, en
  su código o en el del proyecto que llama hasta tres niveles: dónde falla, dónde
  propaga un fallo con `?`, y dónde hace `panic` o `unwrap`. Una lente sobre cada
  función de un proyecto dice cuántos tests la alcanzan, por lo que nombran, y al
  pulsarla los ejecuta. En un programa,
  no en una librería, un `pub` que ningún otro archivo usa, tests incluidos, es
  una pista (`H1001`) con su reparación, que solo da el editor. Con un volcado
  abierto (`tondo.useDump`), `hover` añade lo que sus frames tenían en esa variable.
- Mientras el depurador está parado (`textDocument/inlineValue`), las
  variables y parámetros que usan las líneas de la función donde paró hasta
  esa línea, para que el editor muestre su valor junto a ellas.
- Definición y referencias de variables, parámetros (también en argumentos con
  nombre), funciones, métodos, tipos, campos, variantes, constantes, traits,
  anotaciones (también sus campos en los argumentos de un uso) y módulos; las
  de la librería estándar se abren desde una copia en la caché. La de la ruta
  de `embed.text` o `embed.bytes` es el archivo que lee.
- La definición del tipo de un binding, un campo o un parámetro; las
  implementaciones de un trait o de un tipo (sus `impl`) y de un método de un
  trait; quién llama a una función y a quién llama (call hierarchy); y los
  traits que implementa un tipo o los tipos que implementan un trait (type
  hierarchy).
- Renombrar una declaración del programa cambia cada referencia; un campo
  escrito con el nombre de una variable, `User { name }`, pasa a
  `User { fullName: name }`.
- Autocompletado: tras `valor.`, los campos y métodos que ese valor puede
  usar, también los que implementa el runtime: no las funciones de su tipo
  sin `self`, ni los campos `priv` o las funciones no públicas de otro
  módulo; tras `modulo.`, que el archivo importa, sus declaraciones públicas,
  las de un módulo estándar como las muestra `tondo api`; tras `Tipo.` o
  `modulo.Tipo.`, sus funciones sin `self`, como `Random.seeded`, y las
  variantes de un enum; y si no, las variables y parámetros de la función
  hasta el cursor, las declaraciones del módulo, los módulos que usa, los que
  no importa todavía, con el `import` que los trae, y las palabras clave,
  las que abren una construcción como plantilla con sus partes por rellenar
  (`match`, `for`, `fn`...). Donde empieza un argumento, los nombres de los
  parámetros de la llamada que no se dieron todavía, `nombre: `; en las
  llaves de un record escrito por el nombre de su tipo, `User { ... }`, sus
  campos que faltan. Lo que declaran los módulos que el archivo no importa
  y empieza por lo escrito, de la stdlib y del proyecto, se escribe con su
  módulo (`uuid.Uuid` para `Uui`) y añade su `import`. Tras `valor.`, además, lo que lo convierte en una
  construcción alrededor: `match`, `let`, `some` y `ok`, `if` y `not` si es
  un `Bool`, y `for` si es una colección o un rango. Tras `let x: T = ` o
  `var x: T = `, o en un argumento de un parámetro de tipo `T`, lo que da un
  `T` va primero y preseleccionado, salvo la variable que se declara.
  Tras `@`, las anotaciones visibles, y dentro de sus paréntesis los campos
  que faltan, como los parámetros de una llamada. En la ruta de `std.embed`,
  lo que hay en el directorio escrito hasta el cursor.
  En un `import`, el siguiente segmento de los módulos que puede nombrar:
  `std`, el paquete y sus dependencias, y tras `std.` los módulos estándar,
  cada uno con lo que ofrece según el comentario que lo abre.
  Cada elemento lleva su declaración y su documentación; el de una función,
  sus parámetros y su resultado junto al nombre, y al elegirlo escribe sus
  paréntesis, salvo si los hay ya, y abre la ayuda de sus parámetros.
- Resaltado semántico de cada nombre según lo que declara (módulo, tipo, enum,
  trait, parámetro, variable, campo, variante, función, método), de las
  palabras clave, los textos, los números y los comentarios; del archivo
  entero o de las líneas de un rango. Una variable `var` o un parámetro
  `mut` o `var` llevan el modificador `mutable`, que la extensión de VS Code
  subraya.
- Enlaces (`textDocument/documentLink`): cada `import` al primer archivo de
  su módulo, y cada ruta de `std.embed` al archivo que lee.
- Los colores escritos como `Color.hex("#rrggbb")` (o `#rrggbbaa`) y
  `Color.rgb(r, g, b)` con literales, que el editor muestra y deja elegir;
  el elegido se escribe como estaba: el texto hexadecimal o los números.
- Hover de una palabra clave: qué hace, un uso y el tema de la guía. El de
  un `?` o un `fail` dice qué da y qué propaga ahí: el valor, y el error o
  `none` que devuelve de la función o el closure, con el error de la
  función si es otro; en `main` o un script, que el error termina el
  programa.
- Los símbolos de un archivo y su formato canónico (21 del lenguaje), entero o
  en las líneas de un rango; los bloques, corchetes de varias líneas, imports
  y comentarios que se pliegan; y la selección que crece del token a los
  corchetes que lo rodean, su línea y el archivo.
- Renombrar la carpeta de un módulo del proyecto
  (`workspace/willRenameFiles`) cambia los imports de él y de los módulos que
  contiene, y los nombres con que se usa.
- Al empezar, analiza los proyectos de las carpetas del editor, para que sus
  problemas se vean antes de abrir sus archivos, y le pide que vigile sus
  `.to`, `tondo.toml` y `tondo.lock`: lo que cambia en el disco, como tras un
  checkout, se analiza de nuevo. Lo que nada usa o nada alcanza (W1001,
  W1002, W1003, W1006, W1007) lleva la etiqueta `Unnecessary`, que el editor
  atenúa.
- El código de cada diagnóstico enlaza a `tondo-explain:<código>`, lo que
  `tondo explain` dice de él (sección 7.13), y sus `related` (22.3 del
  lenguaje) van como `relatedInformation`: la primera declaración de lo que
  se declara dos veces, campos y variantes incluidos; el binding que otro
  ocultaría; el método del trait que un `impl` no cumple o repite; el
  `impl` con que otro se solapa; el primer `derive` de uno repetido.
- Las reparaciones de los diagnósticos (22.4 del lenguaje), cada una como
  acción `quickfix`, preferida si es `safe`, y una acción `source.fixAll` que
  aplica las seguras del archivo que no se tocan entre sí. La acción
  `source.organizeImports` añade, en orden, los imports de los módulos que el
  archivo nombra sin importar y quita los que no usa; la extensión de VS
  Code la aplica al guardar. Entre las reparaciones están escribir el método
  que le falta a un `impl` (`E1114`), con la firma del trait para ese tipo y
  un `panic` que dice que falta, y los campos que le faltan a un literal
  (`E1102`) cuando cada uno tiene un valor del que parte uno nuevo: `0`,
  `0.0`, `false`, `""`, `none`, `[]` o `[:]`. Una variable o un parámetro
  sin usar (`W1002`, `W1003`) se renombra a `_nombre`, como decisión: a veces
  es un error que no conviene ocultar. Un `match` que no cubre todos
  los casos (`E1204`) ofrece, además del brazo del primero que falta, uno
  para cada caso que falta, hasta 32; y un nombre privado de otro módulo
  (`E1501`), declararlo `pub` en el archivo que lo declara, como decisión
  porque cambia lo que el módulo ofrece. Un nombre desconocido que declara
  un módulo estándar (`Uuid`, `encode`) dice cuál y se escribe con él,
  añadiendo su `import` si falta: segura si solo uno lo declara, y una
  decisión por módulo si son varios, primero los que el archivo importa.
- Refactors de una selección, cuando el editor los pide y no para la
  bombilla (`triggerKind` 2): extraer una expresión a una variable, con un
  `let` antes de su sentencia, salvo si ahí podría evaluarse cuando antes no
  (tras un `and` o un `or`, dentro de un bloque o un closure de la línea, en
  un brazo); y extraer líneas enteras de un bloque a una función, con las
  variables de fuera que leen como parámetros y las que se leen después como
  su resultado, que propaga con `?` el error de la función que las contenía.
  Una variable `var` de fuera, o un parámetro `mut` o `var`, pasa prestado
  con `mut` (`total: mut Int`, llamado con `mut total`); si las líneas usan
  `self`, la función nueva es un método del mismo tipo con el mismo
  receptor, llamado con `self.`. No se ofrece si las líneas salen del
  bloque (`return`, `break`, `continue`, `defer`). Sobre
  un `let` leído una sola vez, en la sentencia siguiente y no tras lo que
  pueda saltarlo o retrasarlo, escribir su valor allí y quitar el `let`.
  Cada refactor se ofrece solo si el programa, con él aplicado, no tiene un
  error que no tuviera.
- Sobre el nombre de una función de un proyecto, un test de ella en los
  tests del módulo (`archivo_test.to`, que crea si no existe, con
  `import std.testing`): la llama con el valor del que parte cada parámetro
  sin valor por defecto y termina en `testing.failNow`, que dice qué falta
  escribir. No se ofrece para una función genérica ni para un parámetro de
  un tipo sin tal valor.
- Code lenses *Run*, *Debug*, *Debug Live* y *Profile* sobre el `main` de un
  programa, o sobre la primera sentencia de un script, en el archivo que lo
  contiene, con las órdenes `tondo.run`, `tondo.debug`, `tondo.debugLive` y
  `tondo.profile` y la URI del archivo como argumento, que el editor
  implementa. Sobre cada función, método, tipo y trait de un archivo, salvo
  `main`, cuántas referencias tiene y, en un trait, cuántas
  implementaciones, con la orden `tondo.showReferences` y como argumentos la
  URI, la posición y las ubicaciones, que el editor muestra como sus
  referencias.
- Si el editor no lo pide, *Run test* o *Run suite* sobre cada test y cada
  suite, con la orden `tondo.runTest`, que el servidor ejecuta
  (`workspace/executeCommand`): corre `tondo test` con ese test, o los de la
  suite, aparte del servidor, y dice cómo fue con `window/showMessage`, el
  pánico o el error que lo hizo fallar, con lo que escribió en
  `window/logMessage`.
- Al escribir `}` (`textDocument/onTypeFormatting`), el bloque que cierra
  toma el formato canónico, si el archivo se lee; la extensión de VS Code
  lo activa con `editor.formatOnType`.
- Si el editor lo pide con `"tests": true` en `initializationOptions`, la
  notificación `tondo/tests` le da las suites y los tests de un proyecto cada
  vez que cambian al analizarlo, aunque no estén guardados:
  `{"root": <uri>, "tests": [{"id", "parent", "name", "suite", "bench", "fuzz", "location"}]}`,
  con los ids de la lista de `tondo test --list` (15.4 de testing), el
  `parent` como id o `null`, `bench` si el test es un benchmark (10.4 de
  testing) y `fuzz` si hace fuzzing (10.6 de testing). Los tests de los
  archivos de otro sistema llevan además `system`, su nombre (`"macOS"`):
  esta máquina no los ejecuta, y el editor los muestra sin ejecutarlos.
- Un proyecto con archivos de un sistema (6.8 del lenguaje) se analiza para
  cada sistema en que corre: los diagnósticos de los otros van con los de
  esta máquina, los de solo uno con su nombre delante (`on macOS:`), como en
  `check`. Un archivo de otro sistema se analiza como lo compila ese sistema,
  con su hover, su autocompletado y su navegación. La definición de una
  declaración de un archivo de sistema lleva a la de cada sistema, y su
  hover dice en qué archivo está la de cada uno.

Las posiciones cuentan bytes UTF-8 cuando el editor lo admite y unidades
UTF-16 si no.

### 7.5 Programas en ejecución

Un programa de Tondo que arranca con `TONDO_DIAGNOSTICS=1` atiende a las
herramientas que lo observan en un socket Unix, `$TMPDIR/tondo-<uid>/<pid>`,
dentro de un directorio que solo su usuario puede abrir; si no puede abrirlo,
como en un contenedor sin un `TMPDIR` donde escribir, lo dice una vez en la
salida de error, con por qué y qué dar, y sigue sin él. Lo sirve un hilo
propio del runtime, así que responde aunque sus workers estén ocupados o
bloqueados. Sin esa variable el programa no abre el socket ni cuenta nada para
las herramientas, así que no paga por ellas; `tondo trace -- <program>` y
`TONDO_DUMP` la dan por puesta. Un programa que termina borra su socket, y
`tondo ps` borra los de los que terminaron sin hacerlo. Las herramientas
llegan también al programa de un proceso que ven en otro sistema de archivos,
como desde un contenedor que comparte los procesos de otro (`kubectl debug`,
`docker run --pid=container:<caja>`): por `/proc/<pid>/root`, en el
`TMPDIR` de ese proceso, cuando pueden leerlo; `ps` los lista con el pid que
tienen aquí.

Las órdenes que miran un programa en ejecución, `ps`, `counters`, `blocked`,
`requests`, `trace`, `profile`, `dump`, `logpoint`, `reload` y `debug`, llegan
con `--via <command>` a uno de otra máquina o de un contenedor: ejecutan
`<command> tondo relay <name>`, como `ssh host`, y hablan con el programa por
la entrada y la salida de ese `tondo relay` (sección 7.6); `ps` ejecuta allí
`tondo ps`. Si ese comando no llega al programa, dicen lo que dijo, y si no
encontró `tondo`, cómo ponerlo allí.

- `ps` lista los programas del usuario en ejecución: su proceso, cuánto llevan
  en marcha y su línea de órdenes; con `--json`, como `programs` de
  `tondo-ps-0.1/1` (sección 7.12).
- `counters` muestra cada intervalo, un segundo si no se da otro, los
  contadores de un programa, nombrado por su proceso o por el nombre de su
  archivo cuando un solo programa lo tiene: cada nivel con su valor y cada
  total con su ritmo por segundo desde la vez anterior. `--count` para tras
  esas veces. Con `--json` escribe un objeto por línea, `{"pid", "uptime_ms",
  "counters": [{"name", "unit", "value", "rate"}]}`, con `rate` solo en los
  totales y `unit` `bytes`, `us` (microsegundos) o vacía.

Los contadores del runtime, por grupos:

| Grupo | Contadores |
|---|---|
| `memory` | `held`, los bytes asignados ahora; `allocated`, bytes; `allocations`; `objects`, los strings y boxes vivos; `regions`, los bytes de los trozos que tienen las regiones ahora, con los pocos que cada hilo guarda para las suyas; `regions_kept`, los de los trozos que los hilos comparten para las siguientes; `region_allocations`, los valores que hicieron las regiones mientras se contaba |
| `collector` | `collections`; `freed`, objetos de ciclos liberados; `paused`, el tiempo que los workers esperaron al colector; `longest`, la pausa más larga |
| `tasks` | `live`; `ready`, las que esperan un worker; `spawned`; `yields`, las veces que una tarea dejó su worker a las que esperaban, en un `tasks.checkpoint()`, porque el monitor lo pidió |
| `profile` | `samples`, las muestras que un perfil o una traza tomaron de los hilos |
| `workers` | `total`; `limit`, los que el programa tiene, por `TONDO_WORKERS` o por los procesadores; `idle`, los que duermen; `polling`, 1 mientras uno espera los eventos de la red, que `idle` no cuenta; `in_c`, los que están dentro de una llamada a C; `replaced`, los que tomaron el puesto de uno que tardaba en C; `added`, los puestos al lado de uno que una tarea retenía; `c_calls` |
| `timers` | `pending` |
| `net` | `connections`; `read` y `written`, bytes de `std.net` |
| `http` | `client.requests`; `server.requests`; `server.active`, peticiones que se están atendiendo |
| `grpc` | `client.calls`, `client.active` y `client.failed`, las llamadas de los canales; `server.calls`, `server.active` y `server.failed`, las que sirven sus servicios, gRPC-Web y Connect incluidos; falla la que termina con un status que no es `Ok`, o la que su cliente deja antes |
| `sockets` | `tcp`, `listening`, `udp` y `unix` abiertos |
| `descriptors` | `files`, `pipes` y `total` abiertos |
| `processes` | `running` y `started`, los procesos que lanzó el programa |
| `os` | `cpu`, el tiempo de procesador; `resident`, la memoria en RAM; `threads` |

Los del programa (14.25 de la librería estándar) forman el grupo `program`.
Los sockets del propio canal no cuentan, ni la memoria de su hilo, así que
observar un programa no cambia lo que muestra.

`trace` graba lo que hace un programa en ejecución, nombrado como en
`counters`, o uno que arranca tras `--`: un ejecutable, o un archivo `.to` o
un proyecto, que compila como `run`. Un programa que arranca espera a la
herramienta antes de `main`, así que la traza lo cubre entero. Graba hasta
que el programa termina, pasa `--duration` o llega Ctrl-C, que termina
también el programa que arrancó, y escribe dos archivos, `<output>.json` y
`<output>.folded`, con `<programa>-<pid>` como `<output>` si no se da. Si el
programa que arrancó termina por una señal o con un estado distinto de 0, sin
que la traza lo terminara, `trace` lo dice:

- una línea de tiempo en Trace Event Format, que abre Perfetto: una pista por
  hilo, con un tramo por cada vez que una tarea corrió, nombrado por la
  función que la tarea ejecuta y con el lugar donde esperó al parar; los
  `spawn`, con su lugar; las llamadas a C de un milisegundo o más; los
  pánicos; y las pausas del colector, en una pista propia;
- un perfil de CPU en *folded stacks*, una línea por pila con cuántas muestras
  la tuvieron: el runtime mira dónde está el hilo que corre con cada
  milisegundo de procesador, tan a menudo como lo permite el reloj del
  sistema.

Mientras nada traza el programa, grabar no cuesta más que comprobarlo.

`dump` escribe un volcado de un programa en ejecución, nombrado como en
`counters`, en `<output>` o en `<programa>-<pid>.dump.json`: un JSON con sus
contadores, cada tarea con su estado (`waits`, `ready`, `runs` o `in C`), la
pila de donde está, dónde se lanzó y dónde tomó los locks que tiene, sus
contextos con los campos que no tienen su valor inicial, y su memoria viva.
Para ver dónde están las tareas que corren, los workers se paran un momento,
y el que no llega a un punto donde pararse da su pila por una señal. En un
build de depuración cada línea es uno de esos puntos: una tarea que calcula
sin llamar a nada se para en su línea siguiente, y el volcado tiene sus
valores, de los que `dump test --bench` hace un benchmark. Un
programa que acaba en un pánico, en una señal fatal o en un deadlock deja su
volcado antes de terminar, con los valores, y dice en la salida de error dónde:
en `TONDO_DUMP=<dir>` si se da, que crea si falta, y si no en la caché de
Tondo, `$XDG_CACHE_HOME/tondo/dumps` o `~/.cache/tondo/dumps`, un directorio
que solo su usuario puede abrir, donde quedan los 20 últimos. Si no puede
crearlo, como con un sistema de archivos de solo lectura, lo dice una vez,
con qué dar en `TONDO_DUMP`, `stderr` primero, y termina igual. Al fallar,
nada de ese camino espera un lock sin plazo, porque el hilo que falló puede
tener cualquiera, de libc, del asignador o del runtime: lo que podría
encontrarse uno tomado, como leer los valores, lo hace una copia del proceso
que termina a su plazo. Un fallo dentro del propio informe termina el programa
en el acto, por la señal del primero, y un informe que no acaba en 30 s lo
termina igual, con la línea `tondo runtime: the crash report did not finish in
30 s`. En macOS, un fallo fuera del código del programa deja el volcado sin los
valores, porque la copia que los lee tomaría allí los locks que ese fallo puede
tener; el volcado lo dice en `values_left_out` y el informe en una línea. Si
la copia no acaba a su plazo, el volcado dice en `values_cut` qué hacía al
terminarla; si uno de los locks que toma sigue tomado después de esperarlo 50 ms,
o 2 s al fallar, no la hace y `values_left_out` dice cuál. Si uno de los que hacen falta para
leer las tareas sigue retenido, el volcado sale sin las tareas ni los
contadores. En un contenedor, que se reconoce
por `/.dockerenv`, `/run/.containerenv` o
`KUBERNETES_SERVICE_HOST`, dice también cómo sale de él: con `docker cp`, con
`TONDO_DUMP` en un volumen o en los logs; de un tmpfs, al que `docker cp` no
llega y que se va con el contenedor, dice cómo guardar el siguiente. Con `TONDO_DUMP=stderr` el volcado no va a un archivo sino a
la salida de error, que los logs de un contenedor o de CI guardan aunque sus
archivos se pierdan: comprimido, en base64, entre las líneas
`-----BEGIN TONDO DUMP-----` y `-----END TONDO DUMP-----`, en una sola
escritura; `tondo dump read <log>` lee el último de un log, también con el
prefijo que un runtime de contenedores pone a cada línea. Vale igual para
los volcados de `kill -QUIT` y de `TONDO_DUMP_WHEN`. No cuesta nada mientras
el programa corre: se escribe al fallar. `TONDO_DUMP=off` no deja ninguno, y
solo un `TONDO_DUMP` dado pone en marcha lo que un volcado de un programa en
marcha muestra, como los eventos y el orden de los locks. Un pánico que
`recover` detiene no es un fallo, y uno de un test lo informa `tondo test`. `dump`
nombra cada marco, así que su volcado se lee en otra máquina; uno al fallar
se nombra al leerlo, con el ejecutable del programa.

Con `TONDO_PANIC_FORMAT=json`, lo que termina un programa por un fallo se
escribe en la salida de error como una línea JSON, en lugar del informe de
texto (15.7 del lenguaje), para las herramientas y los agregadores de logs.
Su `format` es `tondo-panic-0.1/1`, y sus campos, en orden alfabético:

- `kind`: `panic`; `fault`, una señal fatal o un stack overflow; o `error`,
  el error con que termina `main` (20.10 del lenguaje).
- `code`, el código del pánico, `P0001` o uno propio, y `name`, el nombre
  estable de uno del lenguaje (`bounds`), del fallo (`stack-overflow`,
  `SIGSEGV`) o `null`; `error_type`, el tipo de un `error`, o `null`.
- `message`, el mensaje o el `Display` del error, y `data`, los datos del
  pánico (15.7 y 22.2 del lenguaje), cada uno con su tipo de JSON (un
  `Float` que no es finito, como su texto), o `null`.
- `source`, la ubicación (`file`, `line` y `column`), y `stack`, los frames
  como en el informe de un test que falla (15.3 de testing): `function`,
  `source`, `task`, que es `0` en la tarea del fallo y crece en cada tarea que
  la lanzó, y `times`.
- `recovered`: `true` en un pánico que el programa recuperó y que la
  biblioteca informa, como el de un handler de `std.http`.
- `context`, los campos `@log` del contexto de la tarea (11.16 del lenguaje)
  como textos, o `null` sin ninguno.

~~~json
{"code":"cache.corrupt","data":{"entries":12,"key":"users","ratio":0.75},"error_type":null,"format":"tondo-panic-0.1/1","kind":"panic","message":"the cache index is corrupt","name":null,"recovered":false,"source":{"column":9,"file":"src/cache.to","line":41},"stack":[{"function":"Cache.load","source":{"column":9,"file":"src/cache.to","line":41},"task":0,"times":1}]}
~~~

Sin la variable, o con otro valor, el informe es el de texto. El volcado de
`TONDO_DUMP` describe su pánico con el mismo objeto.

Un volcado guarda además las variables de cada frame de cada tarea, con sus
partes hasta cuatro niveles y cien por nivel: las muestra una copia del programa
hecha con `fork`, que puede romperse o colgarse sin dañar el volcado. Una variable
que la rompe se salta y las demás siguen, y todo acaba en tres segundos.
Un build sin sondas, el de producción, las guarda también: el compilador dice dónde
dejó cada variable en cada tramo del código, cuya ubicación no cambia el código
generado, y dónde guarda cada función los registros de quien la llama, y el
programa guarda los registros antes de un pánico. Los de una tarea que espera
salen de los que dejó al cambiar de pila y de las tablas de unwind del ejecutable,
`.eh_frame` en Linux y `__unwind_info` en macOS. Cada frame inlineado tiene las
suyas. En ese build una variable que el código ya no usa no existe y no aparece,
salvo los números de un `panic` escrito en el programa, que ese pánico conserva en
código que solo él ejecuta, y una que siempre vale la misma constante, que la tabla
guarda y aparece desde su primera línea. Un record que el código guarda campo a
campo, cada uno en su variable, aparece entero, con los campos que siguen donde los
dejó el código y `<gone>` en los que no. En una comprobación que falla, de límites, de
desbordamiento o una división por cero, tiene las variables que siguen donde las
dejó el código que comprobaba, mientras nada del camino del pánico las pisa: el
programa guarda todos sus registros al entrar en él, con una llamada que no cambia
ninguno, y el código que comprueba es el mismo que sin ellas. La tabla de dónde
está cada variable va comprimida en el ejecutable, y solo un volcado la lee.
`dump read` las da con `locals [<tarea> [<frame>]]`, por defecto el primer frame
de la primera tarea con variables, y con `print <ruta>`, como `user.name` o
`items[2]`; `tondo dap` las abre en el ámbito `Bindings` y en `evaluate`.
`tondo dump diff <a> <b>` dice qué cambió entre dos volcados de un programa: la
memoria por sitio, las tareas que empezaron, acabaron o se movieron, las variables
de los frames que están en ambos y los contadores.

Con `TONDO_DUMP_WHEN` junto a `TONDO_DUMP` el programa se vuelca solo, sin parar:
`every=5m` cada ese tiempo, `memory=512m` sobre esa memoria residente, o `memory=90%`
sobre ese porcentaje de lo que el programa puede tener: el límite más bajo de su
cgroup, pasado el cual el kernel lo mata sin volcado, o la memoria de la máquina;
`stall=30s` cuando pasa ese tiempo sin que nada se mueva habiendo tareas listas o
peticiones en curso; `request=5s` cuando una petición lleva ese tiempo, una vez cada
una; `cpu=90`
sobre ese porcentaje de un núcleo, `keep=10` guarda los últimos diez y `size=1g`
los que quepan en ese espacio, separados por comas. Lo que pasa de un umbral vuelca
como mucho una vez por minuto. Sin `TONDO_DUMP`, `kill -QUIT` escribe en stderr dónde está cada tarea y el programa
termina por esa señal: un programa que parece parado lo dice sin haber preparado nada. Con `TONDO_DUMP`, `kill -QUIT` pide un volcado sin
herramientas ni socket y el programa sigue, salvo que `process.signals` tome esa
señal. Un programa que termina con el tiempo de sus cleanups agotado (11.11 del
lenguaje) deja también uno, solo donde dice `TONDO_DUMP`, en
`<programa>-<pid>-cleanups.dump.json.gz`: su mensaje es la línea que escribe en
stderr. Estos volcados, que el proceso espera al terminar hasta 10 segundos, van
comprimidos en `.dump.json.gz`; el de un fallo no, porque allí corre lo menos
posible. Todas las herramientas leen los dos.

`heap` da la memoria viva también por tipo. Son muestras: `TONDO_HEAP_RATE=4096`, los
bytes entre dos, la acerca a la cuenta exacta. Una cuenta exacta en un build sin
sondas recorrería la pila en cada asignación; 4096 costó un 7 % más que el valor por
omisión en un programa que solo asigna, y 512 un 55 %.

Con `TONDO_DUMP_COMMAND` en el entorno, cada volcado que se escribe se entrega a ese
comando de `sh`, con su ruta en `TONDO_DUMP_FILE`, que lo saca de una máquina o un
contenedor que van a desaparecer. Un programa que cae lo espera hasta 60 segundos.

Cada volcado tiene una firma: el motivo, el código del pánico y las funciones donde
estaba, sin valores ni líneas, que cambian de un fallo o un build a otro. `tondo dump
group <dir>` agrupa por ella los volcados de un directorio, los fallos más frecuentes
primero, con `--since <commit>` los que aparecen después de él, según el repositorio
de aquí; `tondo dump issue <dir> <firma>` escribe uno como una incidencia en Markdown,
y `tondo dump report <archivo>` da todo lo que dice uno como una página HTML
sin dependencias, cuyas ubicaciones llevan `data-file` y `data-line`; el comando
*Open Dump Report* del editor la abre y las sigue, también en lo que no esté aquí.
*Show Failures From Dumps* marca en el código dónde cayó cada fallo de un directorio,
y las líneas de los órdenes de locks que pueden bloquearse, que aún no cayeron.

Un programa que muere sin volcado puede dejar un core del sistema, en Linux o en
macOS, que no dice su ejecutable y necesita `--executable`. `tondo
dump read <core>` lo lee como un volcado, y `tondo dump core <core> [--executable
<archivo>] [--output <ruta>]` lo escribe como uno, junto al core por omisión, para
un ejecutable que no esté donde el core dice o para que lo lea lo demás. Da la señal
y dónde estaba cada tarea, también las que esperaban y a qué, y cada hilo con código
del programa, con las líneas de la tabla del ejecutable, que un build con `--strip`
conserva; en un programa que guardaba eventos, también ellos y las peticiones sin
responder. Da los valores de cada marco que el optimizador dejó, de las tareas paradas
también, con los registros que guardaron y lo que dicen las tablas de marcos del
ejecutable: números, cadenas, registros, enums, tuplas, arrays, mapas y conjuntos, por
la forma de cada tipo que el build guarda, con `<secret>` donde el programa lo pide,
hasta 32 elementos y 8 niveles. Lo que solo el código del programa puede mostrar, como
una vista, sale como `?`. No da contadores ni memoria por sitio. Un
ejecutable de otro build se rechaza, y un core comprimido dice cómo descomprimirlo.
`<core>` puede ser el pid de un proceso que `coredumpctl` tiene, o `-` para leerlo de
la entrada, como lo da el kernel: con `|/usr/bin/tondo dump core - --output
/var/dumps/%e-%p.dump.json` en `core_pattern` cada fallo deja un volcado y no un core
de gigas.

`tondo dump serve <dir> [--port <n>]` sirve en `127.0.0.1` una página con los fallos de
un directorio, que se actualiza al llegar volcados, con cuántas veces cayó cada uno a lo
largo del tiempo y un filtro de los que aparecen tras cada commit, y el informe de cada
uno; solo esta máquina la ve, y una petición solo nombra un fallo por su firma. Con `--output <archivo>`
escribe la página una vez.

`tondo dump test <archivo> [--frame <n>] [--bench]` convierte un fallo en un test: toma la función
más interna de la tarea que falló de la que el volcado tiene todos los argumentos, o
la del marco `<n>`, y escribe en el archivo de tests de su módulo un test que la llama
con esos valores, escritos como código. Luego lo ejecuta y dice si falla como el
volcado. Si un valor no se puede escribir como código, no deja nada y dice por qué.
Se ejecuta donde están las fuentes del programa. Lee la función y escribe el test
bajo ese directorio, y falla si el volcado nombra un archivo fuera de él.
Con `--bench` escribe en su lugar un
benchmark de esa llamada, para el volcado de un momento lento: un test que llama a
`testing.bench` con el nombre de la función y un closure que la llama con esos
valores (10.4 de la especificación de tests), e importa `std.testing` si el archivo
no lo hace. Ese benchmark no comprueba su respuesta, porque la herramienta no sabe
si lo que da la llamada es igual en la ejecución siguiente: lo descarta con `_ =` y
lo dice en un comentario con el código que la comprobaría,
`assert(testing.bench(...) == ...)`. Lo ejecuta una vez y dice si la llamada falla,
en cuyo caso el benchmark mide el fallo. `tondo mcp` lo ofrece en `dump_test` con `bench`, y el editor, al
escribir un test de un volcado, deja elegir el benchmark.

En lugar de un volcado toma una grabación (`tondo run --record`), con
`--function <nombre>`: la llamada de esa función que más líneas corrió en la
grabación, contadas en su tarea, o con `--at <probe>` la que corría en ese
probe, que `ran` o `timeline` nombran. Una reproducción la busca de principio a
fin, otra se para donde empieza y toma sus valores, y el test, o el benchmark
con `--bench`, se escribe como desde un volcado, con un comentario que dice de
qué llamada viene. `dump_test` lo ofrece con `function` y `at`.

`tondo dump trend <dir>` lee los volcados del último proceso de un directorio, tres
por lo menos, y da la memoria y las tareas del primero al último; de la memoria, la
del heap (`held`), la de las regiones (`regions`, nulo si ningún volcado tiene nada en
ellas) y la residente, y qué sitios crecen: los que suben en cuatro de cada cinco
pasos entre los volcados en que corre `main`, sin contar la bajada del final, de más a
menos, con su ritmo. Los sitios salen de muestras: si lo que creció el heap o las
regiones vale menos de cuatro, lo dice en `few_samples`, con lo que creció, los bytes
entre dos muestras y la variable que toma más, y es nulo si no.
Lo mismo de las tareas por el lugar donde están: una fuga de tareas es un sitio que
se llena. `tondo dump redact <archivo> <salida>` deja un volcado que se puede
compartir: sin valores, contextos, argumentos, peticiones, eventos, textos de objetos
ni las palabras del pánico, y con dónde estaba cada tarea. `dump group` dice el commit
donde se vio cada fallo por primera vez y por última.

Lo que el programa marca `@secret` (9.2 del lenguaje) se muestra como `<secret>`
en el volcado, el depurador y sus partes; en un build de depuración que tiene
algo marcado, los objetos del volcado no llevan el texto de sus `String`, que no
saben de quién son. Nada se oculta por su nombre o su tipo sin esa marca. Una
grabación guarda los bytes que entraron al programa, y un depurador vivo puede
leer su memoria: `@secret` protege lo que se muestra, no el proceso. Con
`TONDO_DUMP_VALUES=off` en el entorno del programa el volcado no lleva valores:
ni variables, ni campos de contextos, ni textos de objetos, y `dump read locals`
lo dice; otro valor que no sea `on` hace lo mismo, para que una errata no los
muestre. El mensaje del pánico sigue en él, porque lo escribe el programa.

`dump read` muestra un volcado: sin más, un resumen, con por qué se tomó, la
memoria, con la que tienen las regiones cuando tienen alguna, las tareas por
estado y dónde esperan, y dónde se asignó la memoria viva; `tasks`, cada tarea con los marcos del programa; `task <id>`, una con
todos sus marcos; `heap`, la memoria viva por sitio y tipo; y, en el
volcado de un build de depuración, `objects`, cada objeto vivo por tipo, y
lo que más memoria mantiene viva, por los dominadores del grafo de objetos, y
`object <address>` uno: su tipo, su tamaño, dónde se hizo, su texto si es un
string, los objetos que apuntan a él y la cadena más corta que lo mantiene
vivo desde la pila de una tarea. Con `--json`, la misma vista como JSON, en
`tondo-dump-read-0.1/1` (sección 7.12).

Cada tarea del volcado que espera algo del programa, que es todo menos el tiempo
y la entrada o salida, lleva qué espera, las tareas que pueden acabar la espera y cuánto lleva. Una tarea parada
en una espera dice además si algo la reclamó para despertarla (`woken`): parada
y reclamada, su despertar se perdió, salvo que vaya de camino. Con
`TONDO_WAKES=1` en el entorno del programa, el runtime guarda de cada tarea sus
últimas 16 esperas y despertares (`wakes`), que dan `dump read tasks` y, de las
tareas que esperan algo del programa, que es todo menos el tiempo y la entrada o
salida, y de las que perdieron un despertar, `tondo blocked`: cuándo se
paró, qué esperaba y dónde; qué tarea le pasó un valor por un canal sin búfer; y
cuándo volvió a correr y qué acabó la espera, un despertar, una cancelación o su
plazo. Los oye por los enganches del depurador, así que un programa sin ella no
paga nada. `why` diagnostica
con eso: el mensaje, las tareas que acabaron con un error que su handle guarda y
nadie leyó, con dónde se lanzaron y el error, que `tasks` lista también y que a
menudo es lo que otra espera; las tareas que se esperan en ciclo, las que retienen a otras
y a cuántas, directa o indirectamente, la espera más larga, los grupos de tareas
en una misma pila y dónde está la memoria; es también lo primero que `tondo dap`
escribe al abrir un volcado. `stacks` agrupa las tareas por su pila y las da de
las más pobladas a las menos, y `find <texto>` busca sin mirar mayúsculas en el
mensaje, las variables y sus partes, los contextos, las pilas, los textos de los
objetos y los sitios de memoria, cada sitio una vez y lo más hondo que esté.
`requests` da las peticiones HTTP y gRPC en curso, de la más antigua a la más
nueva: su método, su ruta sin la query, cuánto llevan y qué tarea las atiende, y
`served` las últimas respondidas, cada una con su línea de tiempo.
Solo un programa con `TONDO_DUMP` o `TONDO_DIAGNOSTICS` las apunta, y
`TONDO_DUMP_VALUES=off` las quita. `events` da lo último que hizo el programa,
hasta 256: las tareas que empezó y que acabaron, los pánicos, también los que un
`recover` paró, las peticiones, las esperas de 100 ms o más y las pausas del
colector, cada uno con cuánto antes del volcado fue. Solo los apunta un programa
con `TONDO_DUMP`, `TONDO_DUMP_VALUES=off` los quita, y `why` da los diez últimos.

Cada tarea lista dice dónde espera (`ready`): `in` es `next` junto al worker
`worker`, que la despertó desde la tarea que corre; `own` en la cola de las
tareas que empezaron las tareas de ese worker; o `shared` en la cola de la que
toman todos. Junto a un worker lleva cuánto hace que la pusieron ahí
(`waited_ms`); en la cola de un worker, cuánto hace que ningún otro worker toma
de ella (`untaken_ms`), un tiempo que se apunta cuando la cola se llena estando
vacía y cuando otro worker toma de ella, no cuando su propio worker toma la
primera, y que por eso no dice que la cola esté quieta; en la cola compartida,
ninguno. Una que un worker acaba de tomar y aún no corre no está en ninguna cola
y no lleva `ready`. El volcado que pide un depurador no los lleva, porque
corrieron con el programa parado. `scheduler` da lo que mira
`TONDO_CHECK_SCHEDULER` (7.17): cada worker vivo con la tarea que corre, las que
empezó (`turns`), si tiene otro puesto a su lado (`held`), si lo pusieron al
lado de uno retenido (`beside`), si no corre ninguna tarea porque duerme, espera
los eventos de la red o se retiró (`free`), si está en una llamada de C (`in_c`)
y si otro ocupa su lugar en ella (`replaced`); cuántos duermen (`asleep`), si
uno espera los eventos de la red (`polling`), si alguno fue avisado para mirar
(`told`), las retiradas que se deben (`retiring`), los workers con otro puesto a
su lado, vivos o ya retirados (`marked`), los que suplen a otro (`standing_in`),
si el monitor vigila o duerme (`monitor`), los dominios buscados (`sought`) y si
hay un timer vencido (`timer_due`).

Un volcado pedido, con `tondo dump`, `kill -QUIT` o `TONDO_DUMP_WHEN`, mira el
planificador hasta cien veces, a un milisegundo, antes de parar el programa, y
apunta en cada tarea lista cuántas miradas seguidas siguió lista en su sitio
mientras un worker dormía o esperaba los eventos de la red (`unmoved_looks`);
el de un `P0020`, las de su comprobador. `why` nombra en `lost` la que siguió
así cien miradas, y dice si en el planificador que el volcado muestra
(`scheduler`) un worker duerme o espera los eventos de la red; si allí ya
ninguno lo hace, dice que uno dormía o esperaba: un despertar que perdió el
planificador, no el programa.
Juzga por sus miradas y no por el reloj, que en un programa reanudado tras una
pausa daría por perdida una tarea que va a correr enseguida; otro volcado no
nombra ninguna. `tondo blocked` da, tras las esperas, una línea por cada tarea
lista que lleva un segundo o más en su sitio, las demás contadas por sitio, y
una de los workers y el monitor, que dice cuántos duermen y si uno espera los
eventos de la red.

Cada ejecutable guarda de dónde vienen sus fuentes, salvo con `tondo build
--no-source-links`: el repositorio y el commit del programa, el `remote.origin.url`
de su repositorio y su `HEAD`, y los de cada dependencia, la URL y el commit de
`tondo.lock`, sin credenciales, y un hash de cada archivo, también fuera de un
repositorio; `<std>/` viene con el propio `tondo`. Guarda además cómo se compiló:
si es un build de depuración y para qué nivel de procesador (`--cpu`). Los volcados lo copian, `dump read` dice de qué commit es y cuántos
archivos no están aquí como se compilaron, y `sources` da cada uno. `tondo source
<archivo> --from <volcado|grabación|ejecutable>` busca el archivo de la tabla de
compilación aquí y en la caché. Si la copia local cambió y no hay repositorio,
la muestra como modificada. En un volcado, `tondo dap` da solo el nombre de un
archivo local que no figure en la tabla. La biblioteca estándar viene con la
herramienta.

Para consultar por Git los repositorios que indica el build hay que arrancar
`tondo source` o `tondo dap` con `--fetch-sources`. Para `tondo mcp` se aplica
además la sección 7.9. Git puede usar las credenciales
locales antes de recibir el archivo. Esta opción solo se debe usar con builds de
confianza. En el editor la activa el usuario con `tondo.fetchSources`. Ni el
proyecto ni una petición del depurador pueden activarla. El depurador da una
referencia al archivo del commit y lo pide al abrirla. Toda copia de la caché o
descargada debe coincidir con la huella registrada, también al abrirla de nuevo.
Si difiere, por ejemplo por cambios sin confirmar al compilar, se informa del
error. Si coincide, se guarda en la caché y admite breakpoints como un archivo
local.

Un volcado, una grabación o un ejecutable pueden venir
de otra máquina: de sus nombres de archivo, `tondo` usa solo los que da un build,
relativos y sin partes vacías, `.` ni `..`, y los lee bajo el directorio al que
pertenecen, sin seguir un enlace que salga de él. Lo que trae de un repositorio se
guarda en la caché bajo el hash de su repositorio, su commit y su ruta. Un programa
que corre aquí, lanzado o adjuntado por el depurador, da sus nombres como son,
también la ruta con que se ejecutó un script fuera de un proyecto; de esa ruta, una
grabación da la copia que guarda, y un volcado, solo el nombre.
El enlace de una línea sale de plantillas para GitHub,
GitLab, Bitbucket, Gitea, Forgejo y Azure DevOps, por el dominio; otro host escribe
la suya en `tondo.toml`, con `{repo}`, `{commit}`, `{path}` y `{line}`:

~~~toml
[source]
url = "https://git.acme.com/{repo}/blob/{commit}/{path}#L{line}"
~~~

`tondo logpoint <pid|nombre> <archivo:línea> [<texto>] [--max <n>] [--for <segundos>]`
muestra lo que una línea de un programa que corre tiene cada vez que pasa por ella, sin
pararlo ni compilarlo de nuevo, también en un build sin sondas: con el texto
`"pedido {order.id}"`, sus partes, y sin él, cada variable. Para eso el compilador
deja al principio de cada línea de un build sin sondas una llamada que no es nada:
unos `nop` que no tocan registros, salvo en los bucles que no llaman a nada, donde se
notaría. El logpoint escribe la llamada con todos los hilos parados y la quita al
llegar a `--max`, 100 por omisión, o al irse la herramienta. Dice en su salida de
error cuando está puesto, también con `--json`, para que un script haga pasar la línea
después. En el código optimizado, el sitio de una línea puede ir antes del código que
da valor a sus bindings: lo que el sitio no sabe, un logpoint sin `--if`, `--dump` ni
`--stop` lo toma en el siguiente sitio del bloque con código entre los dos, cuando la
misma tarea llega a él en el mismo marco, y solo si ese código no le da valor, de modo
que es el que tenía en la línea pedida. Ese valor dice de dónde viene (`from` en
`--json`), y la salida para personas añade `(as line N leaves it)`. Si la tarea sale
del bloque por otro camino, o vuelve a la línea antes, el hit va como estaba, con `?`
lo que no se sabe; dos segundos es el tope de esa espera. Con `--if <condición>`
solo cuentan las veces en que se cumple, que se evalúa en la copia del proceso, así
que las demás cuestan igual. Cada vez detiene esa
tarea mientras una copia del proceso muestra los valores, como en un volcado.
Necesita `TONDO_DIAGNOSTICS=1` y Linux: otro sistema no deja a un programa cambiar
su código, y lo dice. Medido en cinco programas el tiempo no cambia más que su ruido,
un 2 % como mucho, y el ejecutable crece menos del 1 %; una función que casi solo llama,
como una recursiva, ejecuta hasta un 25 % más de instrucciones y tarda un 5 % más. Con
`--no-logpoints` en `run`, `build`, `test`, `asm` o `size`, o `logpoints = false` en el
`[build]` del `tondo.toml` raíz, el compilador no deja esas llamadas: el build es otro en
la caché, y un logpoint o un breakpoint de un build así se rechaza diciendo cómo se
compiló y que se compile sin eso. El editor pone un logpoint
en la línea del cursor de un programa que elige de los que corren, con su texto y su
condición, y muestra lo que llega en un panel. Con `--dump <archivo>` esa vez deja
además un volcado de todo el programa tal como estaba allí, sin pararlo más que el
volcado: una foto de producción en el momento que importa. Vale para una sola vez,
salvo que `--max` diga otra cosa. Con `--stop <segundos>` esa vez es un breakpoint de esa
tarea sola, en un build sin sondas: la tarea espera, con dónde está y sus valores, hasta
que se pulse Enter, pase el tiempo o se vaya la herramienta, y el resto del programa
sigue, lo que deja mirarlo con `dump`, `blocked` o `counters`. El tiempo es obligatorio:
un servicio no se queda parado porque alguien se fue.

`tondo requests <pid|nombre>` sigue las peticiones HTTP y gRPC de un programa que corre,
las que están en curso y las 32 últimas respondidas, por todas las tareas que tocan: una
tarea trabaja para la petición de la tarea que la lanzó. Cada petición guarda hasta 64
pasos, con cuántos milisegundos después de llegar ocurrió cada uno, su tarea y su línea:
qué tarea la toma, qué tareas lanza, qué esperó cada una y durante cuánto, si fue al menos
un milisegundo, cuándo acabó y si hizo panic. Lo que una tarea hace después de responderse
la petición no cuenta. Cuesta lo mismo que el resto de lo observable: solo lo guarda un
programa que sirve a las herramientas o deja volcados. `dump read <archivo> requests` da
lo mismo de un volcado, el MCP lo da con `requests` y `dump_read`, y el editor en la
vista *Tondo Requests* del panel de depuración, para un programa depurado, uno al que se
adjunta o un volcado, donde cada paso abre su línea. El adaptador la responde a la
petición `requests`, propia de Tondo. Cada tarea dice la petición para la que trabaja, en
`tasks`, en un volcado y en el nombre de su hilo en el editor. `break <lugar> request
<texto>`, y `--request <texto>` en `logpoint`, valen solo en las tareas de una petición cuyo
método y ruta contienen el texto; en el editor, una condición que empieza por `request`.
`why` dice de cada petición en curso qué la retiene, siguiendo la espera de su tarea por las
tareas que pueden acabarla, `dump diff` cuántas había en curso en cada volcado y cuánto
tardaron de media las de cada clase, y `dump serve` dónde esperan las peticiones de un
directorio: el tiempo sumado por línea y por lo que esperaban, con la línea de tiempo de las
más lentas en un dibujo, una fila por tarea y sus esperas, que el editor abre con *Show the
Timeline* en cada petición de su vista. `dump trend` dice además qué clases de petición, por
método y ruta sin sus números, se van haciendo más lentas entre los volcados de un directorio.

`tondo debug <pid|nombre>`, el `attach` del editor y `debug_start` del MCP también valen
con un programa sin sondas, con `TONDO_DIAGNOSTICS=1` y en Linux: un breakpoint es entonces
un logpoint con `--stop` que trae un volcado de todo el programa tal como estaba allí, y lo
que se pregunta al depurador se lee de ese volcado, así que el editor muestra el punto rojo
normal con su pila, sus variables y sus partes, con condición o como logpoint. Solo se para
esa tarea, y el resto sigue: el evento `stopped` lleva `allThreadsStopped: false`. Una
parada retiene la tarea 300 segundos como mucho, una sola a la vez, y se suelta con
`continue` o al irse la herramienta. `next`, `finish` y `step` siguen paso a paso: la tarea,
y solo ella, para en la siguiente línea de su función o de las que la llamaron, solo de
esas, o de cualquiera del programa, que es entrar en sus llamadas, no en las de la librería
estándar. Un paso que el programa no llega a dar deja la tarea donde estaba y vuelve a decir
su parada, para otro paso o `continue`. Todo esto se escribe al pedirlo, en las llamadas
que el programa ya deja previstas: el código compilado es el mismo y un programa que nadie
depura no paga nada.
`hits` cuenta donde se llega, igual que una condición, sin parar la tarea. `pause` no detiene nada: da una foto del programa,
que sigue. No hay evaluar llamadas ni cambiar valores: hacen falta sondas, y el
comando lo dice. Las variables son las que el código optimizado conserva en esa línea.

Un programa con `TONDO_DUMP`, en el depurador o con `TONDO_LOCK_ORDER=1` apunta en qué
orden toma cada tarea los locks de `std.sync` mientras tiene otro, y un ciclo es un
interbloqueo que aún no ocurrió: lo dice por stderr y `why` lo repite, con dónde se
tomó cada uno, aunque las tareas nunca coincidan. `tondo test` lo mira siempre, salvo
al medir con `--bench`, y lo da como aviso del test que lo cierra, y `tondo test
--lock-order` hace fallar ese test con `P0019`, también al medir. `tondo test --checks`
y `TONDO_CHECKS=1` hacen lo mismo junto con las demás comprobaciones de 7.17.
Dos lectores no se esperan, y no cuentan.

`tondo blocked <pid|nombre>` da ese mismo grafo de un programa que corre, con
las tareas cuyo despertar se perdió y las esperas y despertares de cada una, y
el comando `blocked` del depurador el de un programa parado.

El código seguro no tiene carreras de datos, pero una actualización se puede perder: una
tarea lee una celda de `std.sync` y la escribe después, y entre medias otra tarea la
cambió. El compilador avisa con `W1016` cuando la escritura usa lo leído, con la reparación
que lo hace un solo `update` en un `Mutex` o un `RwLock` si lo leído no se usa después, y
`tondo test` avisa de lo que ve ocurrir: siempre, salvo al medir con `--bench`, mira los `Mutex`, `RwLock` y `Atomic` y, si una tarea
lee y escribe en la misma función una celda que otra escribió entre medias, deja un aviso
en ese test, que no falla, en `warnings` de su intento en el informe: el MCP lo da con el
informe y el editor en la salida del test y en el panel de problemas, con su línea. Con
`--schedules` el orden lo provoca: tras leer una celda, la tarea puede ceder ante las demás,
según la semilla. Solo ve lo que pasa en esa
ejecución, y no sabe si lo escrito viene de lo leído. `add` y `compareExchange` miran el
valor que cambian y no pierden nada. Medido en un programa que solo toma locks, cada
operación cuesta unos 50 ns más, y fuera de los tests nada.

`dump plugin <lldb|gdb>` escribe en la caché de `tondo` el comando `tondo`
de lldb o de gdb, un script de Python, y dice cómo cargarlo: `command script
import <archivo>` o `source <archivo>`. Con el programa parado, `tondo
[tasks | task <id> | heap | objects | object <address>]` hace que el
programa escriba un volcado, llamando a `tondo_rt_dump_to` de su runtime, con
la pila de la tarea parada, y lo muestra como `dump read`. En un build de
depuración, gdb y lldb leen además las líneas del programa en su DWARF
(sección 7.6), y `tondo locals` y `tondo print <expresión>` muestran los
bindings del marco elegido como `locals` y `print` de `tondo debug`: el
comando llama a `tondo_rt_debug_to` del runtime, que los lee del marco con
lo que el compilador dejó en la tabla del depurador, dónde guarda cada
función las direcciones de sus bindings y cuáles tienen valor.

La memoria viva sale de muestras que el runtime toma siempre, como Go: una
asignación por cada 512 KiB de media, a intervalos al azar, con la pila que
la hizo, mientras vive. Lo que hacen las regiones se muestrea aparte, al
mismo ritmo, y vive hasta que su región suelta el trozo en que está: un
volcado da también la memoria en regiones por sitio. Mientras las
herramientas cuentan, cada valor que hace una región pasa por el camino lento
de la región, que lo cuenta; un programa que nadie mira no lo paga. Una muestra de `n` bytes cuenta por
`n / (1 − e^(−n / 512 KiB))`, así que sus cifras son estimaciones; el sitio
es el código del programa que asignó, pasando por la librería estándar, y el
tipo, el del valor que hacía la sentencia o la colección que cambiaba, que el
compilador anota junto a cada llamada sin coste al ejecutar.

### 7.6 Depurador

`--debug`, en `run`, `build` y `test`, compila un build de depuración: sin
optimizar, con una sonda donde empieza cada línea y lo que el depurador
necesita para leer los bindings de cada función. El ejecutable tiene además
su DWARF, que gdb y lldb leen, en macOS en un segmento `__DWARF` del propio
ejecutable, sin `dsymutil` (salvo con `--strip`): cada función del programa,
con su nombre y su código, y la línea de la que viene cada parte de su
código, una por sentencia, así que paran en `archivo.to:línea`, avanzan por
líneas y nombran en sus pilas la línea de cada marco. Una línea empieza para
ellos después de su sonda, y cada binding está en su sitio desde donde se
define, para que lo lean al parar. Un build sin `--debug` no tiene nada de
eso, ni su coste.

`tondo debug` depura un build de depuración: compila con `--debug` un archivo
`.to` o un proyecto, o arranca un ejecutable, y el programa espera antes de
`main` a que se le diga que siga; o se adjunta a uno en ejecución, nombrado
como en `counters`, que arrancó con `TONDO_DIAGNOSTICS=1`. Con `--via
<command>` se adjunta a uno de otra máquina o de un contenedor: ejecuta
`<command> tondo relay <name>`, como `ssh host` o `docker exec -i caja`, y
`tondo relay` une su entrada y su salida a la conexión del programa allí,
sin abrir puertos; el acceso es el del comando. `--test <id>` depura
un test del proyecto, solo, con sus snapshots y las entradas de su fuzz store
(10.6 de testing): dice cómo terminó en lugar de los frames del runner; con
`--schedule <seed>`, sus tareas corren en el orden de esa seed (8.10 de
testing), la que nombra un fallo de `tondo test --schedules`, y el editor
la da como `"schedule"` en `launch`. Lee una orden por
línea, de la terminal o de su entrada, y con `--json` escribe cada respuesta
y cada evento como una línea de JSON, para una herramienta o un modelo:

- `break <file>:<line> [if <condición>] [hits <count>] [log <message>]`
  para donde empieza esa línea, o la siguiente con código del archivo;
  `break fn <nombre> ...`, donde empieza cada función con ese nombre, entero
  (`Stack.push`) o el suyo (`push`), y una genérica en cada uno de sus tipos.
  Con `task <id>` tras el lugar, el breakpoint es solo de esa tarea.
  `break on spawn` para cada tarea que empieza en su primera línea, con
  dónde se lanzó; `break on send` y `break on receive`, una tarea que va a
  enviar o recibir por un canal, con lo que tiene; `break on lock`, una que
  encuentra tomado un lock de `std.sync`, con quién lo tiene; `break on request`,
  la que recoge una petición HTTP o gRPC; `break on recover`, un pánico que un
  `recover` va a parar, aunque `catch` no pare en pánicos; y `break on wait <ms>`,
  una que esperó más de esos milisegundos un lock, un canal, otra tarea u otra
  cosa del programa, al acabar la espera. `delete <id>` los quita como a los demás. `cancel <id>`
  cancela una tarea, como `job.cancel()`, y `tondo dap` lo hace con
  `terminateThreads`, que el editor ofrece en cada tarea.
  La condición es una expresión que da un `Bool`; si no lo da, o falla, no se
  cumple. `hits` cuenta las veces que se cumple y para en la
  `n`-ésima, desde ella (`>= n`), tras ella (`> n`) o cada `n` (`% n`). Con
  `log`, no para: escribe el mensaje, cada `{expresión}` cambiada por su
  valor, y sigue. Con `capture` al final, tampoco para: da la pila y los
  bindings de ese punto como `captured`, el estado de un servidor en marcha
  sin detenerlo; `hits 1` lo toma solo la primera vez. La condición y el
  mensaje leen lo mismo que `locals`:
  también lo de las funciones en que está escrito el código de esa línea; un
  nombre que no es un binding de ellas, o una expresión mal escrita, es un
  error al poner el breakpoint. En un build live, `tondo` compila la
  condición con un parche, como `call`, y la tarea la llama en esa línea en
  lugar de leerla, así que puede llamar al código del programa
  (`if isLate(order)`) y la respuesta dice `compiled`. La que el depurador no
  sabe leer y no compila es un error al poner el breakpoint, con el del
  compilador; la que sabe leer y no compila, la lee. Un `reload` que cambia
  el código de esa línea la compila de nuevo para él. `delete <id>` lo quita.
- `disassemble [<frame>]` da las instrucciones alrededor de donde está un
  frame, el primero por defecto, por líneas del programa y marcando la suya.
- `retainers <path>` dice qué mantiene vivo el objeto del heap que tiene un
  binding, o una parte suya: las pilas de las tareas que apuntan a él y las
  cadenas de objetos más cortas desde una pila hasta él, cada objeto con su
  tamaño y dónde se hizo. `memory` da los objetos del programa por dónde se
  hicieron, los lugares con más bytes primero, y cuánto creció cada uno
  desde el último `memory`: entre dos paradas, lo que se acumula.
- `freeze <task>` deja una tarea retenida, o la retiene en su siguiente
  línea si corre, mientras las demás siguen; `thaw <task>` la deja seguir.
- Las expresiones de las condiciones, de los mensajes, de `print` y de
  `watch` leen bindings y sus partes, con índices y claves que también son
  expresiones (`items[i + 1].name`), literales (números, textos, caracteres,
  `true`, `false`, `none` y variantes como `Role.Admin`), aritmética,
  comparaciones, `and`, `or` y `not`, con la precedencia del lenguaje, y los
  métodos `length()`, `isEmpty()`, `isSome()`, `isNone()`, `isOk()`,
  `isErr()`, `contains()`, `startsWith()` y `endsWith()`. Leen los valores
  como el depurador los muestra y nunca ejecutan código del programa, así que
  no cambian nada. Un `Int` y un `Float` se operan como `Float`; un valor que
  no es un número, un `Bool`, un texto ni un carácter es igual a otro si se
  muestran igual, y operar dos de esos tipos distintos es un error.
- `watch <expresión> [if <condición>] [hits <count>]` vigila su valor en el
  marco que se mira: la tarea para en la línea siguiente a la que lo cambió,
  en ese marco o en una llamada suya, con la expresión, sus dos valores y
  esa línea como motivo. Acaba cuando el marco vuelve; `delete <id>` la
  quita antes. Con `if`, para solo en los cambios tras los que la condición
  se cumple, y `hits` cuenta esos cambios como en un breakpoint. La de un
  binding que tiene una celda de `std.sync` (`Mutex`, `RwLock`, `Atomic`), o
  una parte de su valor, la vigila desde todas las tareas y más allá de su
  marco: para la tarea que la cambió, en su siguiente línea, y lee la celda
  mientras nadie la tiene para cambiarla.
- Una tarea que entra en pánico para donde el código del programa lo produjo,
  antes de deshacer su pila, con el texto del pánico como motivo. Con
  `catch error`, también para donde empieza un error: un `fail` del código
  del programa, o un `?` que propaga uno de una función de la librería
  estándar; un `?` que propaga el de una función del programa no vuelve a
  parar. `catch` toma `panic`, `error`, los dos o `none`; por defecto,
  `panic`. Tras `panic`, códigos o nombres de pánicos (`P0001`, `bounds`), y
  tras `error`, tipos de errores, con su módulo o sin él (`ConfigError`,
  `json.DecodeError`), lo limitan a esos; de una unión cuenta el miembro que
  es el error. Un deadlock (`P0013`) para el programa antes de terminarlo,
  donde espera la tarea principal, para ver dónde espera cada una; al
  seguir, termina con su pánico. Cuando locks o tareas que esperan a otras
  forman un ciclo, el motivo lo nombra, y también el informe del pánico sin
  depurador: qué tarea espera qué lock que otra tiene, y dónde lo tomó.
- `continue` sigue hasta un breakpoint; `until <línea>` o `until
  <file>:<line>`, hasta esa línea, o la parada que llegue antes; `step`, hasta la siguiente línea,
  entrando en las llamadas; `next`, hasta la siguiente línea de la misma
  función o de una que la llamó; `finish`, hasta una línea de una que la
  llamó. `step into <nombre>` entra en la llamada de ese nombre que hace la
  línea (`plus`, `items.map`), pasando por encima de las demás, o sigue a la
  siguiente línea si no la hace. `pause`, o Ctrl-C, para el programa. Cada sentencia empieza una
  línea donde se para, también una que no calcula nada, como
  `let ready = true`. Los pasos pasan por encima del código que no está en
  los archivos del programa, el de la librería estándar y el derivado, salvo
  uno que empieza en él; `steps all` los hace entrar y `steps program`
  vuelve a lo de antes. Un paso que sale de una función dice lo que devolvió
  (`returned`), que `locals` muestra también en el marco donde paró.
- `follow` hace que los procesos que el programa empieza desde entonces
  lleven `TONDO_DEBUG=1`: uno que es un build de depuración de Tondo espera
  antes de `main`, hasta 5 segundos, a que un depurador se adjunte, y el
  depurador dice cuál empezó (`child`, con su `pid` y su programa); `follow
  off` lo deja. En una reproducción los hijos no corren otra vez: dice cuál
  empezó que grabó su propia ejecución (`child` con su `recording`), que
  `tondo debug --replay <directorio>` reproduce, y el editor en una sesión
  propia.
- `record [<lines>]` guarda desde entonces cada línea del programa que
  ejecuta cada tarea, con su pila y los bindings que su código puede usar
  como estaban al empezarla, mostrados y recortados, en un historial de las
  últimas `lines` (10000); `record off` lo deja. Con el programa parado,
  `back [<n>]` va `n` líneas atrás en el historial de la tarea parada,
  `reverse` a la última anterior con un breakpoint, y `forward [<n>]`, o un
  paso, hacia delante; pasada la última, al presente. `back until
  <condición>` y `forward until <condición>` van a la línea más cercana en
  que la condición se cumplía, leída con los bindings de entonces. Mientras muestra el
  pasado, `locals`, `print`, `children` y `stack` lo leen, de su marco más
  interior, y `continue` sigue desde el presente. `why <expresión>` va a la
  línea del historial que dio a la expresión el valor que tiene: la última
  que empezó con otro valor, y dice cuál; y de cada binding que esa línea
  lee, según su texto, el valor que tenía y la línea de donde le vino
  (`causes`), para seguir preguntando por ellos. `timeline <expresión>` da
  cada valor que tomó la expresión en la tarea parada, con la línea que se
  lo dio, y `ran <archivo>:<línea> [<expresión>]` cada vez que una tarea
  empezó esa línea, con el valor de la expresión entonces; las 200 más
  recientes, y cuántas hubo.
- Cuando una tarea para, las demás paran en su siguiente línea, y todas
  siguen juntas. `tasks` dice dónde está cada una, también las que esperan,
  en un canal, un lock o un `sleep`, o están listas para seguir, o dentro de
  una llamada de C, donde la llamaron: `task` y
  `stack` muestran sus marcos y sus bindings como los de una parada. De
  una que espera, `for` dice qué: un lock de `std.sync` y la tarea que lo
  tiene, con dónde lo tomó; un valor de un canal o sitio en él, con lo que
  tiene; o el fin de otra tarea.
- `locals` muestra los bindings que tienen un valor en la función donde paró
  la tarea, lo que un closure capturó entre ellos, y después los de las
  funciones en que está escrita cuyos marcos siguen en su pila, cada uno con
  la función de la que es (`from`): las de un closure, la que lo hizo; las de
  un test, sus suites. Así se ve todo lo que el código de ese bloque puede
  usar. Un tipo que implementa `debug.View` (14.42 de la librería estándar)
  se muestra como su vista, y su valor tal cual es `x.raw()`. Un `Ref` y una celda de `std.sync` muestran lo que tienen como un
  record con `value`, que es lo que lee el programa: `Ref { value: 3 }`.
  `print <path>` muestra uno, o una parte suya por su ruta: `user.name`,
  `items[2]`, `scores["x"]`, `pair.0`. Los textos van entre comillas, los
  registros con sus campos, los enums con su variante y las colecciones con
  sus elementos; `children <path> [<start> <count>]` da las partes de un
  valor, cada una con su ruta, todas o las `count` desde la `start`-ésima, y
  cuántas son. Un valor se lee entero, sea cual sea su tamaño; se muestra
  recortado. `print <expresión>` da también el valor de una expresión, con
  su tipo, y la ruta de lo que nombra si es un binding o una parte suya. Un
  binding cuyo valor se movió o se liberó no se muestra.
- `snapshot` da en una respuesta por qué y dónde paró la tarea, cada marco
  de su pila con sus bindings, dónde se lanzó, las demás tareas y las
  últimas líneas de su historial: lo que una herramienta o un modelo
  pediría en varias órdenes. `locals` marca `changed` en un binding cuyo
  valor cambió desde la última vez que mostró ese marco.
- `stack [<task>]` da las funciones de una tarea parada, de dentro afuera,
  y después, en `spawned`, dónde se lanzó la tarea y dónde se lanzó la que
  la lanzó;
  `frame <n>` elige la `n`-ésima para `locals` y `print`, y `task <id>` otra
  tarea parada. Las funciones de fuera muestran sus bindings como estaban al
  empezar la línea que llamó.
- `call <expresión>`, en un build live, da el valor, con su `Display`, de
  una expresión de Tondo que puede llamar al código del programa: un parche
  añade una función que lee los bindings que nombra del marco que se mira y
  la tarea parada la llama en su pila, sin parar en sus líneas. Un error de
  la expresión es el del compilador; una llamada que espera a otra tarea
  parada sigue esperando, y la respuesta lo dice a los 10 segundos. Los
  watches y los logpoints nunca la usan; las condiciones, como dice `break`.
- `goto <línea>`, en un build live, hace que el marco donde paró la tarea
  siga en la sentencia de esa línea de su función, sin ejecutar las de en
  medio, cuando lo que esa sentencia usa ya tiene valor: si no, un error
  dice qué binding no lo tiene. Se muestra ahí al momento y va ahí al
  seguir. Como `restart`, solo desde donde empieza una sentencia; en otro
  punto se niega y dice en qué líneas puede.
- `set <destino> [=] <expresión>` cambia un binding de la función donde paró
  la tarea, o una parte suya (`user.age`, `items[i]`, `pair.0`), al valor de
  la expresión: un número, `Bool`, `Char`, `Byte`, `String` o la variante de
  un enum sin datos (`Role.Admin`), dentro de records, tuplas y arrays. Un
  array que otro valor comparte se copia antes, como hace el programa, si
  sus elementos no tienen nada contado; si no, el cambio es un error. Un
  texto sin comillas que no es una expresión es el texto mismo.
- `context` muestra los contextos de la tarea parada (11.16 del lenguaje), con
  sus campos como `locals`, y para cada campo que no tiene su valor inicial,
  el `with` que se lo dio: el archivo, la línea y la función, o que lo heredó
  de la tarea que la lanzó.
- `quit` termina el programa que arrancó; al acabar la entrada, el programa
  sigue sin el depurador. Un SIGTERM o un SIGHUP al depurador, como los manda
  un script, un editor o una terminal que se cierra, terminan lo que arrancó,
  el programa y las copias de una repetición, como `quit`, y luego al
  depurador, y lo mismo `tondo dap` con lo que lanza; un programa al que se
  adjuntó sigue.

`tondo dap` habla el Debug Adapter Protocol por su entrada y su salida, para
un editor: `launch` compila y arranca un programa como `tondo debug`, o lo
arranca si es un ejecutable, y `attach` se adjunta a uno por su proceso o su
nombre, también con `"via"` como `--via`. Con `"test"`, el id de un test del proyecto que `tondo test --list`
da, `launch` compila los tests del proyecto como un build de depuración y
ejecuta ese test solo; la consola dice cómo terminó. Con `"dump"`, un
volcado (sección 7.5), `launch` lo abre sin programa: sus tareas como hilos,
sus pilas, el estado de cada una y la memoria por dónde se creó. Los
breakpoints, con su condición, sus hits y sus logpoints, los de función
(`setFunctionBreakpoints`), los de datos, que son watches de una variable o
una parte suya (`dataBreakpointInfo` y `setDataBreakpoints`), los pasos, la
pausa, las tareas (`threads`), también las que esperan, la pila de cada una
y, tras una etiqueta, dónde se lanzó, la de un test con sus
suites, con los bindings de cada función, desplegables por partes
(`variables`), los elementos de un array o un set por páginas
(`indexedVariables`), en cada marco un ámbito por cada función en que está
escrita, como la suite de un test, y un ámbito `Context` con los contextos de
la tarea, `evaluate` de una expresión, y en la consola, en un build live, de una que
llama al código del programa, como `call`, `stepInTargets` con las llamadas de la línea,
`gotoTargets` y `goto` en un build live, `readMemory` y `writeMemory` con
`memoryReference` en cada binding (la dirección de su valor en el frame para un
número y la del objeto para lo demás; lo que no se puede leer se cuenta en
`unreadableBytes` y no rompe el programa, y escribir no se puede en una
reproducción ni en la historia), `disassemble` con
`instructionPointerReference` en cada frame (el primero, donde empieza su línea,
que es donde paró), `cancel` y el progreso (`progressStart` cancelable) de
las búsquedas de una reproducción, que terminan su proceso sin mover la sesión,
las órdenes que solo miran
(`memory`, `retainers`, `snapshot`, `tasks`, `freeze`, `thaw`, `record`,
`context`) escritas en la consola,
`completions` en la consola (los bindings, los
campos de un valor tras su punto y los métodos de las expresiones),
`setVariable` y `setExpression`, de una parte también, y las excepciones de un
pánico y de un error (los filtros `panic` y `error`, cuya condición nombra
códigos o tipos, con `exceptionInfo`), y los eventos como filtros (`spawn`,
`send`, `receive` y `wait`, cuya condición son los milisegundos) son
las órdenes de `tondo debug`; lo que devolvió una función al salir de ella
va en el ámbito de los bindings, y `"justMyCode": false` en `launch` hace
que los pasos entren en el código de la librería estándar; con `"record"`
(`true` o cuántas líneas) guarda el historial, por el que van `stepBack` y
`reverseContinue`; con `"followChildren": true` sigue a los hijos, y por
cada uno pide al editor otra sesión con la petición `startDebugging`, un
`attach` a su `processId`; la salida del programa y los logpoints van a la
consola del editor. La petición `table`, propia de Tondo, da una página de
las partes de un valor, como un array o un map de records, por su
`variablesReference`: una fila por parte, con su nombre, y una columna por
campo, o una sola, `value`, si las partes no tienen campos, con cuántas hay
y la parada de la que son; la página siguiente de otra parada es un error.
La extensión de VS Code la muestra con *Show as Table* en el menú de una
variable, en una tabla que se ordena por columnas y se filtra. Otras
peticiones propias de Tondo: `why`, con `expression` y `frameId`, hace lo
que `why` y da la línea, por qué y las causas, y la parada llega después;
`timeline` da los cambios de una expresión en toda la ejecución, con el
probe de cada uno en una reproducción, el probe actual y los de los
checkpoints, y `seek` lleva la reproducción a un probe; `effects` da, para
el marco de `frameId`, lo que cambió cada línea de su llamada la última vez
que corrió, según el historial; `origins`, con `expression`, lo que da la
orden; `diff`, con `from` y `to`, lo que da `diff`; `when`, con `condition`
y `which` (`first` o `last`), lleva la
reproducción como `first` y `last`; y `tasks` da las tareas, dónde está cada
una, qué espera y qué tareas lo tienen. La extensión las ofrece con *Why
Does It Have This Value?* y *Show Its Values over the Run* en el menú de
una variable o del código, que pregunta luego por cada causa y dibuja la
ejecución con sus cambios, que llevan al programa allí; muestra al lado de
cada línea lo que cambió, y *Show What the Tasks Wait For* dibuja las
tareas con una flecha a la tarea que tiene lo que cada una espera. Un
breakpoint en un archivo de otro sistema (6.8 del
lenguaje) queda sin verificar, con el motivo: el programa corre en el de
esta máquina, que no compila ese archivo.

`tondo run --record <dir>` ejecuta un build de depuración del programa y lo
graba en el directorio `<dir>`: sus tareas corren en un solo thread, en el
orden de una seed (8.10 de testing), y el runtime escribe lo que dio cada
llamada a la librería de C que hizo ese thread (el reloj, los bytes
aleatorios, los archivos, la entrada estándar, el sistema) y en qué turno
del planificador llegó cada señal. El directorio guarda además el
ejecutable, sus argumentos, su entorno y el directorio en que corrió.
`tondo debug --replay <dir>` lo ejecuta otra vez bajo el depurador: cada
llamada da lo que dio entonces sin hacerse, salvo escribir en la salida
estándar y de error, que se ve, y cada señal llega en el mismo turno. La
ejecución es la misma cada vez, con sus horas y sus datos, y no toca el
mundo: un fallo que pasó una vez se depura con todas las órdenes de esta
sección. El editor lo hace con `"replay"` en `launch`, y el servidor MCP con
`record` en `run` y `replay` en `debug_start`. En Linux y en macOS. Mientras se
graba, una lectura de la entrada estándar o de un archivo, o una llamada a C
que tarda, detiene las demás tareas. De un archivo que el programa mapea se
guardan los bytes que el mapa muestra en ese momento, hasta 256 MB por mapa, y
la reproducción los da en memoria propia: no ve lo que otro proceso, un `write`,
un `mremap` u otro mapa del mismo archivo cambien después en él. En el mapa de un
dispositivo, de memoria compartida o de más de 256 MB, la reproducción acaba ahí
y dice por qué. La red y HTTP (`std.net`, `std.http`, `std.grpc` y los módulos que
los usan) y los procesos (`std.process`) se graban también: lo que el
runtime hace con ellos en threads propios lo hace ese mismo thread entre
tareas, y `fs.watch` también, que lee inotify o kqueue en ese thread. En
la reproducción los procesos hijos no corren otra vez: el programa recibe
lo que le dieron, pero lo que escribieron directamente en la terminal no se
ve. Un hijo que es un build de depuración de Tondo graba su propia
ejecución en `children/<pid>` del directorio, que se reproduce igual, y así
sus hijos. Si el programa se convirtió en otro con `exec`, la grabación acaba en
esa llamada, y la reproducción también, con estado 0, sin empezar el otro
programa. Del perfilador por muestreo, cuyas señales llegan cuando dice el
tiempo de procesador, se graban las muestras que el programa recibe, y la
reproducción las da sin muestrear. El volcado de un pánico o de un deadlock no
se hace otra vez: la reproducción dice lo que dijo la ejecución y no deja otro.
Un solo thread ejecuta el código del
programa a la vez: un thread de C que llama al programa espera su turno, que
llega cuando el programa está en C, espera o cambia de tarea, y cada vez que
el turno cambia de thread la grabación lo dice. En la reproducción el código
de C corre otra vez, de verdad, con sus threads, y cada llamada suya al
programa espera a su sitio en la grabación, así que se repite igual el C que
solo depende de lo que recibe. Cada thread se reconoce por la llamada a
`pthread_create` del programa que lo empezó; los que empieza la librería de C
por su cuenta, por la función que llaman y por el orden en que llegan. Lo que el C hace por su cuenta desde sus
threads no se graba: si lee la red o archivos, o escribe en ellos, la
reproducción lo hace otra vez y toca el mundo, y si eso cambia lo que hace,
puede no ser la misma. Con threads de C vivos una reproducción no se copia,
así que `back` y `why` la corren desde el principio. La reproducción para
donde el programa hace una llamada distinta de la grabada, o donde la
grabación tiene una llamada de un thread de C que no llega, y dice por qué:
si nada usa la grabación durante 30 segundos con el programa sin correr,
termina en vez de colgarse. Si otro thread terminó la ejecución, como una
segunda señal o el fin del tiempo de sus limpiezas, la grabación lo dice, y la
reproducción acaba ahí con el mismo estado. Las búsquedas de una reproducción
(`first`, `last`, `timeline`) funcionan también sobre la grabación de un crash:
la reproducción se estrella donde se estrelló el programa y dice lo que siguió.
Si una de esas reproducciones acaba antes de tiempo por un fallo de `tondo`, el
depurador dice por qué, y con `TONDO_DUMP` en su entorno deja también el volcado.
Las llamadas se guardan comprimidas, por bloques, salvo el último de un crash.
`tondo run --record <dir> --last <duración>` (`5m`, `30s`, `500ms`; `last` en
`run` del servidor MCP) guarda solo el final de la ejecución, para programas que
corren mucho: cada media duración el programa hace una copia de sí mismo con
`fork`, dormida, y las llamadas empiezan otro archivo; las copias y los
archivos más viejos que la duración se van. La grabación ocupa entonces lo que
ocupan esas llamadas en disco y lo que la copia no comparte con el programa en
memoria, hasta el tamaño del programa por cada copia, de las que suele haber
tres. Si la ejecución falla, la copia más vieja queda esperando, y
`tondo debug --replay` empieza en ella, parado en esa sonda, con todas las
órdenes de esta sección sobre lo que queda. Las copias duran una hora sin
usarse, o lo que diga `--hold <duración>`, viven en esa máquina y no sobreviven a reiniciarla ni al final de un
contenedor: `--last` es para un programa que se investiga donde corre, y para
llevarse una grabación a otra máquina, como en CI, se graba entera. Si la
ejecución va bien, las copias y las llamadas se borran; si es más corta que la
duración, queda entera. Un programa con threads de C no se copia, porque la
copia los perdería, y queda entero también. Un programa que mapea un archivo, o
memoria compartida, deja de copiarse desde entonces, porque la reproducción de la
copia usaría los de verdad, y la grabación sigue desde la copia más vieja, o desde
el principio si aún no hay ninguna, hasta el final. Las grabaciones de hijos que no
escribieron nada en esa duración se borran con lo demás.
Si falla, `tondo run` deja además en el directorio `report.txt` y `report.json`:
dónde acabó, las variables de cada frame allí y de dónde vino lo que lee su última
línea, que duran más que las copias y se llevan a otra máquina, como desde CI.
Si lo que hay que reproducir ocupó el procesador más del doble del tiempo de
`--last`, y más de diez segundos, no los deja, y dice por qué y cómo reproducirla.
`tondo debug --compare <dir> <dir>` compara dos grabaciones del mismo
ejecutable, como una que pasó y otra que falló, y `debug_compare` en el
servidor MCP y *Compare Two Recordings* en el editor hacen lo mismo. Cada una
se reproduce sin parar anotando las líneas que corre cada tarea, y la
respuesta es la primera línea, por orden de ejecución, en que una tarea de una
va adonde la misma tarea de la otra no va: qué difiere en sus variables justo
antes, separando lo que esa línea lee, que decidió el camino, de lo que difiere
sin que ella lo lea, como un reloj; y de dónde vino en la segunda lo que lee,
hasta tres valores, siguiendo `origins` solo por los valores que en la otra
grabación fueron distintos en esa misma línea. Dos grabaciones
de ejecutables distintos no se comparan, porque sus líneas no se corresponden.
En una reproducción, `call isLate(order)` y una expresión de la consola del editor
que llama al código del programa corren en una copia del proceso que acaba con la
llamada: lo que el código cambie no cambia la ejecución, lo que escriba no sale, y
lo que lea del mundo no está, porque la grabación no lo tiene. Para eso `run
--record` y `test --record` compilan como `--live`, sin coste medible.
`tondo test --record <dir>` compara solo los tests que pasan y fallan en la misma
ejecución, con `--repeat` o `--schedules`: guarda la primera vez que pasó y dice
dónde se separa de la primera que falló.
El
directorio guarda también las fuentes del programa, que nombra su DWARF, y
la reproducción lee de ellas sus líneas cuando el archivo no está, así que
se repite igual en otra máquina del mismo sistema, desde cualquier
directorio; con `--static`, en Linux, el ejecutable tampoco depende de la
librería de C de esa máquina. Tiene el entorno del programa y lo que leyó, y se guarda y se
comparte como esos datos.

En una reproducción, `back [<n>]`, `reverse` y `why <expresión>` vuelven al
programa entero como estaba, no a un historial: otra reproducción corre
hasta donde está el programa, y guarda dónde empiezan las líneas de la tarea
parada, dónde habrían parado los breakpoints o cada valor nuevo de la
expresión con la línea que lo dio, y una tercera
corre hasta la línea que eso da, `n` líneas atrás, la última parada de un
breakpoint o la línea que dio a la expresión su valor, y toma el relevo, con
los breakpoints y los ajustes de la sesión. La expresión se sigue en el marco
que tiene su binding, el que se mira o uno donde está escrito, como el que
hizo un closure, y su línea es la que la cambió en cualquier función o
tarea: un método con `mut self`, una función con un parámetro `var`, u otra
tarea a través de un `sync.Mutex`. Cada parada de la reproducción
guarda un checkpoint, una copia del proceso hecha con `fork` donde paró, y
mientras corre guarda otro cada segundo, o cada 4.194.304 probes, hasta 32,
que dejan ir los más viejos; un checkpoint termina con el depurador que lo
pidió, o tras una hora sin usarse. Las reproducciones que vuelven atrás
empiezan en el más cercano anterior, o
en otro anterior si ahí no encuentran lo que buscan, en lugar del principio;
un breakpoint que cuenta sus hits hace empezar desde el principio, donde
empezó a contarlos. En el editor, `stepBack` y `reverseContinue` de una
reproducción son `back` y `reverse`. Allí `timeline` y `ran` miran la
ejecución entera hasta donde está el programa, con otra reproducción desde el
principio que sigue la expresión, igual que `why`, o cuenta las veces que
corre la línea, y
dan el probe de cada línea: `seek
<probe>` lleva el programa a ese punto, antes o después del de ahora.
Lo que una línea recibe de un canal tiene por causa la línea de la tarea
que lo envió, y el resultado de una tarea que espera, la línea en que esa
tarea terminó: `why` y `origins` siguen a otra tarea por ahí.
`first <condición>` y `last <condición>` buscan en toda la ejecución,
con otra reproducción del principio al final que sigue la condición en el
marco de su binding, la primera o la última vez que se cumplió, y llevan
el programa a la línea después de la cual se cumple, antes de que corra.
`diff <probe> [<probe>]` dice qué cambió entre dos probes, o entre uno y
donde está el programa, sin moverlo: los bindings de cada marco de cada
tarea que tomaron otro valor, llegaron o se fueron, las tareas que
empezaron o terminaron, y la memoria por el sitio que la hizo.
`origins [<expresión>]` sigue `why` hacia atrás sin mover el programa: la
línea que dio a la expresión su valor, o sin expresión la línea donde está,
y por cada binding que lee esa línea, la línea que le dio el suyo, y así
hasta lo que el programa leyó, como el reloj, un archivo o los bytes
aleatorios; cada línea se mira una vez, hasta 24 y 8 de profundidad. `checkpoints` da los probes de los que guarda, y
`checkpoints <ms>` cada cuánto guarda uno mientras corre.

### 7.7 Librerías para C

`tondo build --library` compila un proyecto, o un archivo, como una librería
que un programa de C enlaza o carga: escribe en el directorio de `--output`, o
en el actual, la librería compartida `lib<nombre>.so` (`lib<nombre>.dylib` en
macOS), la estática `lib<nombre>.a` y su header `<nombre>.h`, con el nombre
del paquete o del archivo. La librería no tiene `main` ni script; publica las `pub extern fn`
con cuerpo de su paquete (16.16 del lenguaje), y sin ninguna es `E1807`. Una
función con `@plugin.Export` la hace un plugin: publica las tres entradas de
14.48 de la librería estándar, `tondo_plugin_contract`, `tondo_plugin_call`
y `tondo_plugin_free`, cuyos nombres no se reservan para ella.
`check --library` y `test --library` la comprueban y la prueban sin pedir
`main`.

El header declara, con su documentación `///`, las funciones publicadas y los
`extern type` que alcanzan sus firmas: los alias de `std.ffi` con su nombre de
C (`int`, `size_t`, `char*` para `ffi.CString`, `const char*` en un parámetro
de la función o de un callback, que solo lo lee, y `char*` para un
`Pointer[ffi.CChar]`, que es un búfer), los números de Tondo con los
de `stdint.h`, `Bool` como `bool`, un `Pointer[T]` como `T*`, un
`extern fn(...)` como puntero a función y un `extern type` opaco como
`typedef struct Nombre Nombre`. El build imprime cómo enlazar cada una, líneas
que también lleva el header: la compartida con su directorio en la ruta de
búsqueda del programa, y la estática con las librerías del sistema que el
runtime usa y las de `[native] libraries`.

El runtime arranca con la primera llamada, sin función de inicio, y cada
llamada corre en el thread que llama (16.16). Las tareas que lanza siguen tras
volver la llamada. Lo que la librería escribe en la salida estándar se entrega
al terminar cada llamada, y al terminar el proceso. Un pánico termina el
proceso, como en un programa; un fallo de memoria, una instrucción ilegal o un
aborto fuera de sus tareas y de su código va al handler que el proceso tenía.
Una señal de fallo enviada al proceso, como con `kill`, va también a ese
handler, llegue donde llegue, salvo en macOS, que no la distingue de un fallo, y
la de un aborto.
Cada librería contiene el runtime. La compartida solo publica sus funciones,
la entrada que termina su runtime y `tondo_library_handlers`, por la que otra
librería de Tondo del mismo proceso retira los handlers de señal que quedaron
debajo de los suyos, así que un proceso carga varias de Tondo, cada una con el
suyo, también un programa de Tondo con `ffi.Library` (19.3 de la librería
estándar); de la estática, un programa enlaza una sola. `--static` y `--link`
construyen ejecutables: con `--library` son error.

`<nombre>_stop()`, que el header declara, termina el runtime de la librería,
para que se pueda descargar. Cada tarea suya se cancela y corre sus `defer`
como al cancelarse, los procesos que lanzó terminan, como al terminar un
programa, cada thread de su runtime termina, lo que dejó para el
final del proceso, como la salida pendiente, corre ahora y deja de estar
registrado, cada handler de señal que instaló se quita y vuelve el que tenía
el proceso, y lo que guardó para el thread que la llama se libera. Varias
librerías de Tondo terminan en cualquier orden. Si después de la librería puso
un handler el programa, u otra librería que no es de Tondo, ese se queda,
porque puede guardar el de esta para pasarle señales: el de esta solo pasa ya
cada señal al que había antes, y la librería sigue cargada aunque su runtime
terminó. De los otros threads que la llamaron se libera también lo que guardó, salvo la pila
de señales que les puso, en la que el sistema aún puede entregarles una
señal: queda, y una copia de la librería que se cargue después la usa. Una
llamada de la librería en curso en otro thread termina antes, y una tarea en
una espera que cancelar no termina, como leer un terminal en el que nadie
escribe, la deja esperando. Ninguna función
de la librería se puede llamar mientras corre, ni se puede usar después nada
que la librería dio, como un texto que devolvió. Una llamada posterior
arranca el runtime otra vez, como la primera; llamarla dos veces no hace nada
la segunda. Toda librería de Tondo publica la misma entrada también como
`tondo_library_stop`, por la que `ffi.Library` la reconoce. Hasta que termina
su runtime, la librería se mantiene cargada: un `dlclose` sin `<nombre>_stop`
no la descarga. Una librería compartida de Tondo se descarga con su
`<nombre>_stop` y la descarga del sistema, en ese orden.

### 7.8 Targets

`--target <target>`, en `build`, `run` y `test`, compila para Linux en
x86-64, `x86_64-linux`, o en arm64, `aarch64-linux`, desde cualquier sistema
donde corre `tondo`. El ejecutable es estático, con musl, como con `--static`:
no carga librerías del sistema, y las de `[native] libraries` y `--link` son
estáticas. Tampoco carga librerías mientras corre: un programa que puede
llegar a `ffi.Library` (19.3 de la librería estándar) y se compila con
`--static` o con `--target` es un error que dice cómo compilarlo.

El runtime del target de su propia máquina viene con `tondo`; el de otro, en
un pack: el directorio `<dir>/<target>` que escribe `tondo target pack [<dir>]`
de un `tondo` para ese target, con el runtime, la librería de C, el unwinder
y el archivo de inicio de musl, y la identidad del runtime. `TONDO_TARGETS`
nombra los directorios donde están los packs, separados como en `PATH`. Sin
pack es error, y uno de otra versión de `tondo` también: cada uno dice cómo
escribirlo.

`run` y `test` ejecutan un programa de otra arquitectura bajo la emulación de
usuario de qemu: `qemu-<arch>` o `qemu-<arch>-static` de `PATH`, o el que el
kernel tiene registrado en `binfmt_misc`. Sin ninguno es error, que pide
instalar qemu-user; en un sistema que no es Linux, también: el programa
corre en Linux.

Cada build es para un **nivel de procesador** de la arquitectura de su
target, que dice qué características del procesador puede usar su código,
por los flags del generador de código:

| Nivel | Arquitectura | Características |
| --- | --- | --- |
| `baseline` | x64 | SSE3, SSSE3, SSE4.1, SSE4.2, POPCNT y CMPXCHG16B |
| `x86-64-v2` | x64 | las mismas: otro nombre del `baseline` de x64 |
| `x86-64-v3` | x64 | esas, y AVX, AVX2, FMA, BMI1, BMI2 y LZCNT |
| `x86-64-v4` | x64 | esas, y AVX-512 F, DQ y VL |
| `baseline` | arm64 | ninguna: ARMv8.0 con NEON, que tiene todo ARM de 64 bits |
| `native` | las dos | las que tiene el procesador de la máquina que compila |

`x86-64-v4` tal como otros lo definen tiene también BW y CD de AVX-512, para
las que el generador no tiene flag: no se genera nada con ellas.

- El nivel es `baseline` en `build`, `run`, `test` y `build --library`, con
  `--target` y sin él. `--cpu <level>` pide otro, y `cpu` en el `[build]` del
  `tondo.toml` raíz también (sección 3); la opción gana al archivo. `tondo
  asm` y `tondo optimizations` toman `--cpu` del mismo modo, para ver lo que
  un build de ese nivel hace del código.
- Un nombre desconocido es error, que da los niveles de la arquitectura del
  target; un nivel de la otra arquitectura, también, y dice de cuál es.
  `native` con un `--target` que no es esta máquina es error: es el
  procesador de la máquina que compila.
- El nivel solo cambia las características: lo que el generador pone por las
  convenciones del sistema, como la firma de las direcciones de retorno en
  macOS, queda igual en todos.
- El nivel es parte de la identidad del build (6.8 del lenguaje): dos builds
  que difieren en él no comparten nada en la caché. `env.build().cpu` lo da,
  `baseline` y no `x86-64-v2` por defecto (14.3.6 de la librería estándar).
- Antes de que corra código alguno del programa, el runtime comprueba que el
  procesador tiene lo que necesita su nivel. Si le falta algo, el programa
  escribe una línea en la salida de errores y termina con el código de un
  pánico:

  ~~~text
  fatal: this program was built for x86-64-v3 and this processor lacks AVX2 and BMI2: build it with --cpu baseline
  ~~~

  La comprobación corre en cualquier procesador de la arquitectura. Una
  librería la hace cuando arranca su runtime, en su primera llamada.

Lo que cada función necesita del procesador:

- Las funciones de `std.cpu.x64` y `std.cpu.arm64` (14.47 de la librería
  estándar) son una instrucción cada una, que necesita una característica.
  Una función necesita, además del nivel del build, la característica de cada
  una de esas instrucciones que hay en su cuerpo, esté donde esté, también
  bajo un `if cpu.has(...)`; y lo que necesitan las funciones que llama, salvo
  lo que prueba la guarda bajo la que está la llamada. Lo que el nivel tiene
  no se necesita. El compilador lo calcula sobre todo el programa a partir de
  los cuerpos: en el código no se escribe nada.
- Una guarda es el bloque de un `if` cuya condición es `cpu.has(F)` con la
  variante escrita, o varias unidas con `and`: una llamada dentro de ese
  bloque está guardada para esas características. No es una guarda el `else`
  de un `not cpu.has(F)`, ni lo que sigue a un `return` temprano.
- No pueden necesitar ninguna característica `main`, ni el nivel superior de
  un script; un test; una `pub extern fn`; un método que implementa un trait;
  ni una función o closure usada como valor, que arranca `spawn` o que se da a
  C. Es el error `E1809`, en cada llamada o instrucción que trae la
  característica sin guarda, y dice cuál es, la cadena de llamadas hasta la
  instrucción y que se ponga la llamada bajo `if cpu.has(...)`; una
  instrucción escrita ahí mismo, que se lleve a una función propia.
- Cada función se compila para lo suyo: las características del nivel y las
  que necesita. Una función nunca se inlinea en otra que necesita menos, y
  `tondo asm` y `tondo optimizations` lo dicen de la llamada que queda.
- `tondo check` toma el nivel del `[build]` del `tondo.toml` raíz, o
  `baseline`; `build`, `run` y `test`, también el de `--cpu`.

Las versiones de una función por nivel (18.11 del lenguaje):

- Un build de release para un nivel de x64 sin AVX2, `baseline` o
  `x86-64-v2`, compila además para `x86-64-v3` cada función cuyo código usa
  vectores de más de 128 bits, salvo la que pasa uno por un valor `fn(...)`, la
  que lo pasa a una función sin versión y la que llama a C. Esas funciones
  toman y dan esos vectores en registros de 256 bits.
- El runtime prueba el procesador una vez, antes que el código del programa.
  Una llamada a esa función desde código del nivel del build pasa por esa
  prueba y va a la versión donde el procesador tiene lo que `x86-64-v3`
  necesita; desde una versión, va directa a la versión de la otra.
- Un build de depuración, live, de cobertura o de fuzzing no tiene versiones,
  ni uno para un nivel que ya tiene AVX2. `TONDO_VERSIONS=0` en el entorno del
  programa corre el código del nivel del build, como en un procesador sin ese
  nivel. `tondo asm` muestra una versión con su nivel, `nombre (x86-64-v3)`,
  y un volcado muestra las variables de la versión que corre.

### 7.9 `tondo mcp`

`tondo mcp` es un servidor del Model Context Protocol por la entrada y la
salida estándar, un mensaje JSON-RPC por línea, que un agente arranca. Habla
las dos eras del protocolo: la de 2026-07-28, sin handshake, en la que cada
petición dice su versión en `_meta` y `server/discover` da las versiones, las
capacidades y la identidad del servidor; y la de `initialize`, de 2025-11-25 y
anteriores. Una versión que no conoce es el error `-32022`, con las que sí.

Sus herramientas hacen lo que los comandos de `tondo` y el servidor de
lenguaje, cada una con un texto para el modelo y su resultado como datos
(`structuredContent`):

- Código: `check` da los diagnósticos, cada uno con el id de `check --json`
  (22.3) y sus reparaciones; `fix` aplica las seguras, o las que se eligen por
  id, a los archivos del programa, y comprueba de nuevo. `format`, `compact`,
  `expand`, `api` (también de una declaración, y `search`), `graph`, `guide`,
  `explain`, `optimizations` (sección 7.18) y `asm` (sección 7.19).
- Navegación: `definition`, `references`, `implementations`, `calls`,
  `hover`, `complete`, `symbols`, y `rename`, que reescribe los archivos, con
  lo mismo que el servidor de lenguaje da de cada declaración, las anotaciones
  incluidas.
- Proyectos: `new_project`, `add_dependency` y `remove_dependency`.
- Builds: `build`; `run`, con su entrada y un tiempo tras el que el programa
  termina, 60 s si no se dice, y el fallo con que termine como `panic`, el
  objeto de `tondo-panic-0.1/1` (7.5), en sus datos; `test`, con lo que imprime y su informe JSON, y su cobertura si se pide,
  y sus benchmarks con `bench`, comparados con `baseline` o `against`, y
  con `fuzz` la búsqueda de `--fuzz` durante tantos segundos (10.6 de testing);
  `doc_test`, `bind`, `update` y `target_pack`.
- Programas en ejecución: `ps`, `counters`, `trace`, `dump` y `dump_read`.
- Perfiles (sección 7.15): `profile` perfila un programa hasta que termina o
  pasa `duration`, uno en ejecución, un test o lo que miden los benchmarks,
  y da por perfil sus funciones y las líneas del programa que más toman, cada
  línea con su código, y lo que tomó cada label.
- Depuración: `debug_start` abre una sesión de `tondo debug`, viva con
  `live`, y da su id; `debug` le pasa una orden, `reload` incluida, y
  devuelve las respuestas, los eventos y lo que el programa imprimió. Si el
  programa sigue corriendo pasado `wait`, `pause` lo para y `wait` espera a
  que pare. `debug_stop` cierra la sesión.
- Programas vivos (sección 7.10): `run_start` arranca uno, con `watch` si se
  pide, y da su sesión; `run_output` da lo que imprimió desde la última vez,
  y su fallo como `panic` si terminó con uno; `run_input` le escribe en la
  entrada, `run_stop` lo termina y `reload`
  cambia su código, o el de un build vivo en ejecución nombrado como en
  `counters`.

Una herramienta que hace lo que un comando con `--json` da el JSON del
comando (sección 7.12) como sus datos. Las que ejecutan un programa lo
arrancan con `TONDO_PANIC_FORMAT=json` (7.5), así que un fallo llega como
datos y no como texto que haya que interpretar.

Las líneas y las columnas cuentan desde 1, las columnas en caracteres, como
en los diagnósticos, y los paths son relativos al directorio del servidor. Lo
que impide a una herramienta hacer su trabajo, como un build que no compila,
es un resultado con `isError`; un programa que termina con error, tests que
fallan o un formato que no se cumple son su resultado. Sus recursos son la
guía, `tondo://guide/<tema>`, la skill, `tondo://skill`, y la API de cada
módulo estándar, `tondo://api/<módulo>`. Su prompt `runbook`, con un tema
y un caso, da a una persona el runbook de ese tema como mensaje para el
agente, o sin tema la lista de los runbooks para elegir.

`tondo setup` prepara los agentes y los editores de la máquina. Comprueba
que `tondo` compila y ejecuta un programa y que su servidor MCP responde;
escribe la skill, la de `tondo guide --skill`, donde la lee cada agente que
encuentra, `~/.claude/skills/tondo` para Claude Code y
`~/.agents/skills/tondo` para Codex y los del estándar Agent Skills; y
registra `tondo mcp`, con la ruta de este `tondo`, en los dos para todos los
proyectos, con sus propios comandos, `claude` y `codex`. Un agente se
encuentra por su comando en `PATH` o por su directorio de configuración en
el home. Instala además la extensión de Tondo para VS Code en cada editor de
su familia que encuentra, VS Code, VS Code Insiders, Cursor, VSCodium y
Windsurf, por su comando en `PATH` o, en macOS, dentro de su aplicación, con
`<comando> --install-extension <vsix> --force`: el `.vsix` de `--vsix`, o
el del último build de `main` que pasó CI, descargado con `gh`; sin él, dice
cómo conseguirlo, y lo demás se hace igual. Ejecutarlo de nuevo lo actualiza
todo. Dice si el directorio de `tondo` no está en `PATH` y, sin ningún
agente, cómo dar la skill y el servidor a otro.


La herramienta `source` busca archivos locales y copias verificadas en la caché.
Solo puede consultar Git si se inició el servidor con `tondo mcp --fetch-sources`
y la petición indica `fetch_sources: true`. Si la petición lo pide sin ese
permiso, se devuelve un error que explica cómo iniciar el servidor. El permiso
dura hasta que termina el servidor. El registro de `tondo setup` lo deja
desactivado. Git puede usar las credenciales locales con el repositorio que
indique la compilación, por lo que solo se debe permitir con compilaciones de
confianza.

Todo comando de la línea de comandos está en las herramientas de `tondo mcp`, y sus opciones
en los parámetros de estas, salvo los que sirven o unen a los demás: `lsp`, `mcp`, `dap`,
`relay`, `completions` y `help`. El editor los tiene como comandos, y las opciones sin sitio
propio en sus ajustes o en *Run a tondo Command*, que ejecuta cualquier línea. Una prueba
falla si un comando u opción nuevos no llegan.

`tondo guide runbooks` da qué hacer, paso a paso, cuando algo va mal: un crash o un volcado,
un fallo que guardar en un test, un cuelgue, un cambio a un programa en marcha. Cada runbook
es un tema de la guía, y por tanto un recurso `tondo://guide/...`, y las instrucciones del
servidor los nombran. Un resultado que lleva a otro paso lo dice en `next`. Cada paso de un
runbook se ejecuta en las pruebas contra estas herramientas, y lo que dice que da es lo que
da.

### 7.10 Builds vivos

`--live`, en `run`, `build` y `debug`, compila un build vivo: uno de
depuración (sección 7.6) cuyo código cambia mientras el programa corre.
Cada llamada a una función del programa pasa por un slot de una tabla, y la
imagen guarda tablas de lo que un cambio puede necesitar de ella: las
funciones del runtime, que enlaza todas, las de C que llama y la identidad de
cada tipo. Cada build vivo lleva una identidad de cuándo y dónde se hizo,
con la que `tondo reload` lo reconoce, así que dos builds vivos del mismo
programa no son los mismos bytes. Un build vivo atiende siempre a las herramientas, como con
`TONDO_DIAGNOSTICS=1`, salvo con `TONDO_DIAGNOSTICS=0`. Los demás builds no
tienen nada de eso, ni su coste.

`tondo run --watch --tests` ejecuta además, tras cada cambio, los tests que alcanzan lo
que cambió desde el último commit, mientras el programa sigue, y dice cómo fueron.

`tondo reload <pid|name>` cambia el código de un build vivo en ejecución por
el que dicen sus archivos ahora: compila el programa de nuevo, con las
opciones con que se compiló y desde el directorio donde se compiló, y el
runtime pone el código nuevo en memoria y apunta a él los slots de las
funciones que cambian. Las llamadas que empiezan después usan el código
nuevo, también las de las clausuras que ya existían, cuyo cuerpo se llama por
su slot. Cambia en caliente:

- el cuerpo de funciones, métodos, instancias genéricas, implementaciones,
  clausuras y constantes;
- las funciones, métodos, tipos e instancias nuevas;
- los campos, las variantes o la representación de un tipo, cuyos valores
  vivos se convierten (ver más abajo).

La identidad de una función, de una clausura o de la identidad de un tipo
incluye la forma de los tipos que su firma alcanza, y la de una clausura
además su lugar entre las de su función, y cuántas tiene: lo que cambia de
forma es otro, y el código viejo que queda, como una clausura que capturó
valores de la forma vieja, sigue con su versión y nunca mezcla las dos.

Un frame que ya estaba en una función cambiada, también de una clausura o de
otra tarea, pasa al código nuevo en la siguiente sentencia que empieza
(on-stack replacement): a la misma sentencia del código nuevo, la de la misma
línea una vez emparejadas las líneas de la función que no cambian, o la que
ocupa el lugar de una línea cambiada, con los valores que tiene. Cada binding
se reconoce por su nombre, y los valores que hace el compilador, como el
iterador de un `for`, por la sentencia que los hace. El frame no pasa, y
sigue con el código viejo hasta otra sentencia, donde un binding presta un
valor, como dentro de un `lock`, o donde el código nuevo necesita algo que no
puede ejecutar, como un binding de un patrón, un `defer` que ya no está o un
`let` nuevo que puede esperar, porque inicia una tarea o llama a una función o
a un valor de función que puede esperar, o donde lee un binding o un parámetro
que el frame ya entregó; `reload` dice en qué líneas y por qué. Una tarea que
espera la plaza de un límite (11.17) sigue con el código viejo hasta tenerla.

Un frame no se queda atrás por lo que ya pasó, aunque sea un bucle que no acaba. Lo
que el código nuevo necesita en su sentencia y el viejo no tiene —un `let` o un `var`
nuevos, o uno de otro tipo que no se convierte— se ejecuta al pasar, en el orden del
código y con lo que el frame tiene, y con ello lo que eso necesite; un `defer` nuevo se
registra igual. También se ejecuta un `let` escrito de nuevo por encima de un bucle en el
que está el frame, si su tipo no cambió y no guarda un valor con identidad, para que el
cambio se vea, y los `let` que leen lo que se ejecuta otra vez, que están hechos de ello.
Un patrón, como `let (a, b) = ...`, se ejecuta igual. Un `var` es el estado del frame:
conserva su valor, y `reload` lo dice.
Lo declarado dentro del bucle en que está el frame no se ejecuta aparte: llegará a ello
en la siguiente vuelta. `reload` dice qué se ejecuta otra vez. Lo que el frame tiene y el
código nuevo ya no usa no se suelta. Un frame en un bucle escrito de otra forma, que el
código nuevo no puede continuar, empieza ese bucle en su siguiente sentencia.

Una función cuya firma alcanza
un tipo que cambió de forma es otra identidad, y un frame suyo pasa a la
nueva, del mismo nombre y firma, con sus parámetros convertidos como los
demás valores. Lo que vuelve al código viejo vuelve convertido a la forma
vieja: el resultado, para el llamador viejo, y un valor prestado con `mut` o
`var`, que la llamada nueva cambia en una copia convertida que al volver
sustituye al del llamador; siempre que esa vuelta no pierda nada —cada campo
viejo viene de uno nuevo, cada variante nueva existe en la vieja y cada
número cabe—. Si la pierde, o cuando sus parámetros o su resultado cambian
de otro modo, el frame termina con el código viejo. Las funciones que no cambian siguen con su código, y un cambio
posterior que las cambie mueve sus frames, también los que quedaron en
versiones anteriores.

Una clausura cuya función tiene ahora otras clausuras, o cuyas capturas
cambiaron de forma, es otra identidad. La que es ahora es, de las de su
función con la misma firma, la de texto más parecido, si se parece en lo
principal y ninguna otra tanto: un frame suyo pasa a ella con sus capturas
convertidas, que si las cambia vuelven convertidas a la clausura al
terminar, como un valor prestado, salvo si las entrega; y si solo cambió su
número, los valores de esa clausura
hechos antes ejecutan también su código nuevo. Cada captura se reconoce por
su nombre.

Los valores de un tipo que cambió de forma que tiene un frame se convierten
al pasar el frame al código nuevo: como los valores no tienen identidad
(4.1 del lenguaje), la conversión es una copia de la forma nueva, y hasta
entonces el frame sigue con el código viejo y sus valores viejos. Un record
conserva sus campos por nombre; uno de un tipo que también cambió se
convierte, uno de tipo `T` que pasa a `T?` queda `some`, un número que pasa a
otro tipo numérico se convierte como `T(x)` (8.6 del lenguaje), uno nuevo o
de otro tipo empieza con su valor por defecto (9.2 del lenguaje), o si no lo
tiene, con el valor vacío de su tipo —0, 0.0, `false`, `""`, una colección
vacía, `none`, o un record de valores vacíos— y uno que ya no está se
suelta; cuando faltan tantos campos como hay nuevos y, en su orden, sus
valores se convierten, son campos renombrados, y conservan sus valores.
Un enum conserva sus variantes por nombre, con su payload convertido igual,
y sus variantes renombradas del mismo modo; y un tipo que falta es otro de
nombre nuevo, del mismo tipo y con la mayoría de sus campos o variantes, si
es el único así. Las colecciones, opciones, resultados y tuplas se
convierten elemento a elemento; un map o un set inserta de nuevo sus
elementos. Las clausuras y los valores `fn(...)` no se convierten: siguen con
su código viejo y sus valores. Un frame no pasa, y lo dice `reload`, cuando
un campo nuevo o de otro tipo no tiene valor por defecto ni valor vacío, como
un enum, y no pasa, y lo dice la salida de errores del programa, cuando tiene
un valor de una variante que ya no está o un número que no cabe en su tipo
nuevo, hasta una sentencia donde sus valores se convierten. Tampoco pasa, y lo
dice `reload`, cuando el valor por defecto de un campo nuevo o de otro tipo
contiene una función. Un valor de un tipo que no se convierte nunca se cambia
por uno vacío dentro de otro: lo que lo contiene tampoco se convierte, salvo si
su campo ya no está, que se suelta con él.

Lo que guarda un valor con identidad de un tipo que cambió de forma —un
`Ref`, un canal o un valor de `std.sync` con estado, como un `Mutex`—, que
comparten varias tareas, se convierte igual, una sola vez y en su sitio,
mientras ninguna tarea ejecuta código: el runtime detiene cada tarea al
empezar una sentencia. Una tarea que espera —recibir de un canal, enviar a
uno lleno, tomar un lock, esperar una tarea, dormir, o leer de la consola o
de un stream de `std.io`— sin que su espera haya hecho nada todavía deja de
esperar y empieza de nuevo esa sentencia, con el código nuevo, si nada se
movió antes en ella; lo que hizo antes de esperar, como evaluar sus
argumentos, se repite. Las demás esperas, como `updateWhen`, `Barrier.wait`,
leer un archivo o esperar un proceso, siguen. En un build vivo un `Ref`
guarda su valor aparte, donde cabe uno de otro tamaño.

Los contextos y sus campos siguen siendo los mismos aunque cambien de orden,
y el valor inicial de uno que nadie ha leído todavía lo hace el código nuevo.

El código nuevo no se pone cuando una tarea sigue en una sentencia que,
antes de la siguiente, puede usar con el código viejo lo que guarda uno de
esos valores —pasarlo a una función del programa, que ejecuta la nueva, no
cuenta—, como la que espera en una llamada de C o en una espera que sigue;
cuando una tarea tiene tomado su lock; o cuando lo que guarda no se
convierte. Tampoco cuando un frame, una clausura o un valor de función que
se queda en el código viejo, o lo que ese código llama, puede usar después
lo que guarda uno de esos valores. Tampoco cuando un frame puede guardar
valores de un tipo que
cambió de forma en una tarea o en una colección de `std.sync`, que no se
convierten. Por lo mismo no se pone cuando la pila de una tarea no se conoce
entera: la de una que está dentro de más de ocho llamadas de C anidadas, cada
una hecha por una función a la que la anterior llamó de vuelta, y la de una
llamada desde un hilo de C cuyos límites el sistema no dice o que no se
pudieron mirar a tiempo; el mensaje dice cuál de las tres cosas es.

No se aplica, y el programa sigue como estaba, cuando los archivos no
compilan, con sus diagnósticos, cuando los valores con identidad no pueden
convertirse como se dijo, diciendo cuál y dónde, o cuando
el cambio llama a una función de C que el programa no enlaza: el mensaje
pide arrancarlo de nuevo. `reload` dice qué funciones cambiaron y cuáles
añadió, qué pasa con los valores que convierte, y dónde quedan frames en el
código viejo, y termina con estado 1 si no se aplicó.

Bajo `tondo debug --live`, la orden `reload` hace lo mismo, también con el
programa parado: el frame donde paró sigue en el código nuevo al continuar, y
los breakpoints de las líneas cambiadas paran en el código nuevo. `restart`,
con el programa parado, hace que el frame donde paró
vuelva ahí como con `return`, ejecutando sus `defer` y soltando sus
bindings, y que su función se llame otra vez con los mismos argumentos, con
el código que tiene ahora: el programa para en la primera línea de esa
llamada. Lo que el frame ya hizo no se deshace. Solo reinicia el frame donde
paró la tarea, donde empieza una de sus sentencias, y no el de una clausura; en
otro punto se niega y dice en qué líneas puede. `tondo dap` lanza un build vivo con
`"live": true`, atiende la petición propia `reload` y `restartFrame` del
frame donde paró la tarea. La respuesta de `reload` tiene los campos de
`tondo reload --json` (sección 7.12): si no se aplica, sin ser un error,
`message` y `restart`, que dice si el cambio pide arrancar el programa de
nuevo; el editor muestra así qué fue de cada cambio.

Con `tondo run --watch`, y en una sesión `run_start` del MCP, un panic que ningún
`recover` para no termina el programa: su tarea espera en el frame más interno del
programa, tras decir el panic, y las demás siguen. Con el siguiente cambio esa función
empieza de nuevo: se repite la sentencia de su llamador que la llamó, con todo lo que él
tiene, en el código nuevo, y sin llamador, como en `main`, su propia sentencia. Lo que esas
sentencias ya hicieron no se deshace. Si la sentencia entregó un binding, se repite la de
más arriba, y sin ninguna el programa termina como siempre. `reload` dice cuántas tareas
vuelven así. Bajo el depurador, también `tondo debug --live` y el `launch` con `"live"` del
editor, la tarea para antes en el panic: se mira, se guarda el arreglo y al seguir empieza
de nuevo. `values` dice qué tareas esperan, y el editor lo muestra en el indicador de Live,
que lleva a la línea, y en el panel de problemas mientras esperan. Un `tondo run --live` sin más termina con el panic, como cualquier build.

`tondo values <pid|nombre> <archivo> [--for <segundos>]` dice, sin parar nada, lo que cada
línea de un archivo dejó en su frame la última vez que corrió: sus bindings como los
encontró la siguiente línea de ese frame, en un build con sondas. Solo mira mientras una
herramienta pregunta, cinco segundos cada vez, y cada línea como mucho diez veces por
segundo; la última de una función no tiene siguiente línea y no sale. El MCP lo da con
`values`, y el editor lo escribe tras cada línea del archivo a la vista, de los bindings
que esa línea nombra, mientras corre un build vivo, salvo con `tondo.liveValues` en falso, y
al pasar el ratón por un nombre dice el último valor que tuvo.

`tondo eval <pid|nombre> <expresión>` da el valor de una expresión en un build vivo que
corre, sin parar nada, compilada con el código que dicen sus archivos ahora, también lo que
cambió, en el archivo de su `main`: lee funciones, tipos y constantes, no los bindings de
ningún frame, salvo con una tarea retenida por un panic, que se compila en su archivo y lee
además los bindings de su frame, para entender qué falló. La ejecuta una tarea propia. Si hace panic, `eval` lo dice y termina con
estado de error, y el programa sigue. Con `--every <segundos>` repite la expresión, compilada
una sola vez, y escribe cada valor, hasta `--count <n>` veces si se da. El MCP la da con `eval`, y el editor con *Evaluate in a
Running Program* y en la vista *Tondo Live Watches*, con expresiones que siguen al programa
mientras corre.

El editor depura un build vivo por omisión, con F5 y con *Debug*, salvo con
`tondo.debugLive` en falso, y una configuración de `launch` que dice `"live"` manda; un
programa, no un volcado, una grabación ni un test. Lo que una sesión que no es viva rechaza
por eso ofrece *Restart Live*, que la arranca de nuevo viva. `reload` da en `stay_lines`
dónde quedan frames en el código viejo, por archivo y línea, que el editor marca. Con
`tondo.testsOnSave`, tras cada recarga corre los tests que alcanzan el cambio, en su vista de
tests, y los fallos salen en el panel de problemas.

`tondo run --watch` arranca un build vivo y, cuando cambian sus archivos,
también los que embebe, lo cambia como `reload`; si el cambio pide arrancarlo de nuevo, o el programa
ya terminó, lo vuelve a ejecutar, y si los archivos no compilan muestra los
diagnósticos y el programa sigue con su código. Atiende un cambio cuando los
archivos dejan de cambiar, así que lee entero uno que se guarda en varias
escrituras. Un SIGTERM o un SIGHUP a `tondo`, como los manda un script, la
tarea de un editor o un agente a su pid, llega también al programa, y `tondo`
termina cuando él termina; lo mismo con `tondo run --record`.

Un build vivo no libera el código de los parches, y un frame que pasa al
código nuevo deja debajo el suyo viejo, que solo devuelve lo que el nuevo
devuelve: cada reload ocupa algo más de memoria, y cada frame que pasa, uno
más de pila.

La salida estándar de un build de depuración, y por tanto de uno vivo, se
entrega en cada línea, como a una terminal, para la herramienta que la lee.

### 7.11 `tondo graph`

`tondo graph` muestra de qué está hecho un programa: sus paquetes y sus
dependencias, los módulos de cada paquete con sus archivos, los módulos que
importa cada uno, también los de `std`, y los archivos que embebe. No
compila: lee los imports y las llamadas a `std.embed`.

~~~text
$ tondo graph
app  src/main.to
  -> std.console
  -> app.models
  -> shapes
app.models  src/models/role.to src/models/user.to
  -> std.embed
  -> std.json
  embeds src/models/roles.csv
shapes  shapes/src/shapes.to
std.console
std.embed
std.json
~~~

- El argumento es un proyecto, un directorio o un archivo. El proyecto de un
  directorio o archivo es el directorio más cercano hacia arriba con
  `tondo.toml` o `src/main.to`, o el que lo contiene con `main.to`; el de un
  directorio o archivo de sus fuentes, además, se reduce a su módulo, como con
  `--module`. Un archivo fuera de un proyecto es un programa solo (sección 2).
- Un módulo se nombra por su path entero, con el nombre del paquete: un
  import de una dependencia por su alias nombra el paquete. Los archivos de
  un paquete se muestran relativos a su directorio, tras el nombre del paquete
  si es una dependencia. Los tests no forman parte del grafo.
- `--packages` muestra solo los paquetes y sus dependencias, con su alias si
  difiere y `(dev)` las de `[dev-dependencies]`; `--files`, cada archivo y los
  archivos de los módulos que importa.
- `--module <módulo>` muestra solo lo que el módulo alcanza por sus imports,
  directa o indirectamente, y con `--reverse`, lo que lo alcanza a él.
- `--dot` lo escribe para Graphviz y `--mermaid` como flowchart de Mermaid,
  con un grupo por paquete; `--json` como `tondo-graph-0.1/1` (sección 7.12).
- Un módulo que no existe en el grafo, o un directorio fuera de un proyecto,
  es un error del toolchain (estado 3).

### 7.12 Salida para herramientas

Con `--json`, un comando escribe en stdout un solo objeto JSON en una línea,
también cuando falla por diagnósticos. Tiene `format`,
`tondo-<comando>-0.1/1`, y `ok`, si el comando hizo lo que se pedía, y los
campos de su resultado:

| Comando | `format` | Campos |
|---|---|---|
| `check` | `tondo-check-0.1/1` | `diagnostics`; `ok` si compila |
| `build` | `tondo-build-0.1/1` | `output`, o `null`, y `diagnostics`; con `--library`, `files`, `linking` y `diagnostics` |
| `expand` | `tondo-expand-0.1/1` | `expansions`, cada una con `derive`, `location` y `source`, y `diagnostics` |
| `fmt` | `tondo-fmt-0.1/1` | `files`, cada uno con `file` y `changed` (o lo cambiaría, con `--check`), `compact` o `diagnostics` |
| `api` | `tondo-api-0.1/1` | `module` o `file` y `declarations`, cada una con `kind`, `name`, `declaration` y `doc`; sin argumento, `modules` con ellos; con `--list`, `modules`, sus nombres |
| `asm` | `tondo-asm-0.1/1` | `functions`, cada una con `function`, `size`, `constants`, `instructions` (`offset`, `bytes`, `instruction`, `target`, `file` y `line`), `lines` (`file`, `line`, `source` y `optimizations`), `ir_before`, `ir_after` y `rules` (`term`, `rule`, `count` y `tondo`), o `diagnostics` si no compila; con `--thread-locals`, `thread_locals` (sección 7.19); con `--against`, `against`, `changes`, cada una con `function` y `diff`, y `same`; con `--compiler`, `compiler`, `changes` y `same` (sección 7.19) |
| `optimizations` | `tondo-optimizations-0.1/1` | `optimizations`, cada una con `file`, `line`, `column`, `functions`, `kind`, `text` y `source` (sección 7.18), o `diagnostics` si no compila; con `--against`, `against` (`ref` y `commit`), `gone` y `new`, de la misma forma; con `--compiler`, `compiler`, `gone` y `new` |
| `compiler` | `tondo-compiler-0.1/1` | `compiler`, el commit o la ruta del `tondo`, y `path`, dónde está (sección 7.19) |
| `graph` | `tondo-graph-0.1/1` | `root`, `project`, `focus` (el módulo del path, o `null`), `packages` con `name`, `dir`, `dependencies` y `dev_dependencies` (`alias` y `package`) y `tests_only`, y salvo con `--packages`, `modules` con `name`, `package`, `files`, `imports` (`module`, `file` y `line`) y `embeds` (`path`, `file` y `line`) |
| `guide` | `tondo-guide-0.1/1` | `topic` y `text`; `topics` con `--list`; `skill` con `--skill` |
| `update` | `tondo-update-0.1/1` | `lock` y `packages`, con `name`, `dir` y `tests_only` |
| `bind` | `tondo-bind-0.1/1` | `file`, `module`, `libraries` y `added`, las que añadió a `tondo.toml` |
| `target pack` | `tondo-target-pack-0.1/1` | `pack` y `targets` |
| `setup` | `tondo-setup-0.1/1` | `tondo`, `version`, `agents` (`name`, `skill` y `mcp`), `editors` (`name` y `extension`), `on_path` y `messages`, lo que dice sin `--json` |
| `ps` | `tondo-ps-0.1/1` | `programs` |
| `trace` | `tondo-trace-0.1/1` | `timeline`, `profile`, `events`, `samples`, `lost` y `ended` |
| `profile` | `tondo-profile-0.1/1` | `profile`, la ruta; `kind`; `samples`; `duration_ms`; `lost` y `ended`; con `--cpu`, `processor_ms`, el tiempo de procesador que cuentan sus muestras, y `no_samples`, por qué no tomó ninguna, cuando no tomó ninguna; con `--tasks`, `stopped`: si el programa se detuvo para que se vieran sus tareas |
| `profile show` | `tondo-profile-show-0.1/1` | `profile`, `type`, `unit`, `types`, `total`, `duration_ms`, `functions` (`function`, `file`, `flat`, `cum`), `lines` (`file`, `line`, `function`, `flat`, `cum`, `source`), `labels` (`label`, `value`, `total`) y `html`; con `--asm`, `asm`: `function`, `unit`, `value`, `total` e `instructions` (`offset`, `instruction`, `value`, `file` y `line`) |
| `dump` | `tondo-dump-0.1/1` | `file` y `summary` |
| `dump read` | `tondo-dump-read-0.1/1` | la vista por su nombre: `summary`, `why`, `stacks`, `requests`, `events`, `found`, `tasks`, `task`, `locals`, `value`, `heap`, `objects` u `object` |
| `dump group` | `tondo-dump-group-0.1/1` | `groups`: cada fallo con su `signature`, `count`, `reason`, `message`, `at`, `stack`, `lock_orders`, `times`, `file`, sus tiempos y `first_commit` y `last_commit` |
| `dump core` | `tondo-dump-core-0.1/1` | `file` |
| `api --diff` | `tondo-api-diff-0.1/1` | `breaks`, `removed`, `changed` y `added`, cada uno con `name` y su texto, y con `targets` si el cambio no es de todos los targets del paquete; `changed` y `added`, además, con `breaks` y `why` |
| `check --unreached` | `tondo-check-unreached-0.1/1` | `unreached`: cada uno con `name`, `file` y `line` |
| `dump test` | `tondo-dump-test-0.1/1` | `file`, `test` y `reproduces`; con `--bench`, `bench` y `fails` |
| `dump trend` | `tondo-dump-trend-0.1/1` | `dumps`, `seconds`, `held`, `regions`, `resident`, `tasks`, con `piling`, `memory`, lo que crece, y `few_samples` |
| `source` | `tondo-source-0.1/1` | `path`, `state` (`same`, `changed`, `fetched`), `commit` y `link` |
| `blocked` | `tondo-blocked-0.1/1` | `waits`, `cycles`, `holding` y `longest` |
| `values` | `tondo-values-0.1/1` | `values`: por línea, cada binding con `name` y `value` |
| `eval` | `tondo-eval-0.1/1` | `value`, el texto de lo que dio |
| `requests` | `tondo-requests-0.1/1` | `requests`, en curso, y `served`, respondidas, cada una con `method`, `path`, `ms`, `task` y `steps`: `ms`, `task`, `what`, `at` y lo propio de cada paso |
| `logpoint` | `tondo-logpoint-0.1/1` | `hits`: cada vez, su `task`, `text`, `values` y `dump`, y `stack` con `--stop` |
| `dump diff` | `tondo-dump-diff-0.1/1` | `seconds`, `memory`, `started`, `ended`, `moved`, `bindings` y `counters` |
| `dump plugin` | `tondo-dump-plugin-0.1/1` | `file`, el script, y `load`, la orden que lo carga |
| `reload` | `tondo-reload-0.1/1` | `changed`, `added`, `moves`, `stays`, `stay_lines`, `again`, `retried` y `converted`; si no puede, `ok` falso, `message` y `restart` |
| `version` | `tondo-version-0.1/1` | `version`, `backend`, `target` y `features`, lo que ofrece a las herramientas además de sus comandos: `json`, `graph`, `test-events`, `test-exact-many`, `test-watch`, `test-coverage`, `test-bench`, `test-fuzz`, `profile`, `optimizations`, `asm`, `lsp-tests`, `lsp-lenses`, `explain`, `new`, `add` y `fix` |
| `new`, `init` | `tondo-new-0.1/1`, `tondo-init-0.1/1` | `project`, `name` y `files`, los que escribió |
| `add`, `remove` | `tondo-add-0.1/1`, `tondo-remove-0.1/1` | `alias`, y con `add` la tabla, `table` |
| `fix` | `tondo-fix-0.1/1` | `applied` y `skipped`, cada reparación con su `id` y su `title`, `compiles` y los `diagnostics` de después; `ok` si compila |
| `explain` | `tondo-explain-0.1/1` | `code`, `name`, `kind`, `summary` y `examples` (`topic`, `text` y `code`); sin código, `codes` |
| `clean` | `tondo-clean-0.1/1` | `freed`, en bytes, `all`, y `left`, lo que se queda por no tener un nombre de la caché, por su ruta en ella |

Cada diagnóstico es el objeto de 22.3 del lenguaje. Las claves de los
objetos van en orden alfabético; los paths de archivos del programa son los
que se dieron o relativos a su proyecto, y los de `graph`, absolutos.

- Un error que impide el comando, con `--json` o con un `--test-format` que
  no es `human`, es `tondo-error-0.1/1`: `ok` falso, `message`, `status` (`2`
  o `3`) y `usage`, si es de uso; el estado de salida es el mismo.
- `--diagnostic-format json` en `run`, `build` y `test` escribe los
  diagnósticos de la compilación en stderr como un array JSON, en lugar del
  texto, sin cambiar lo demás que escribe el comando.
- `test` da sus formatos con `--test-format` (10 y 15 de la especificación de
  testing): `--json` es `--test-format json`, y `events` da una línea por
  resultado mientras corre. `doc-test` escribe sus registros (21.6 del
  lenguaje), y `counters` y `debug` con `--json`, un objeto por línea mientras
  corren.
- Un programa con `TONDO_PANIC_FORMAT=json` escribe su fallo en stderr como
  `tondo-panic-0.1/1` (7.5).
- Un campo nuevo puede aparecer en la misma versión de un formato; quitar o
  cambiar uno cambia la versión.

### 7.13 `tondo explain`

`tondo explain <código>` dice qué significa un código de diagnóstico o de
pánico: su nombre estable y su condición, del registro de 22.2 del lenguaje y
de 14 de la especificación de testing, y los ejemplos de la guía que lo dan,
cada uno con el texto que dice qué escribir. Sin código, lista todos. Con un
código que no existe es un error del toolchain (estado 3).

### 7.14 Proyectos desde la línea de órdenes

- `tondo new <name>` hace un proyecto en un directorio nuevo, o vacío, de ese
  nombre: `tondo.toml` con `[package] name`, `src/main.to` con un programa,
  `src/main_test.to` con un test, y `.gitignore` con `target/`. `tondo init
  [<dir>]` hace lo mismo en un directorio que existe, el actual si no se da,
  sin tocar los archivos que ya tiene; su nombre es el del directorio, con `_`
  por `-`, o `--name`. El nombre debe ser un identificador, y un directorio
  que ya es un proyecto es un error.
- `tondo add <alias>` añade una dependencia a `[dependencies]`, o con `--dev`
  a `[dev-dependencies]`: `--path`, `--git` con `--tag`, `--branch` o `--rev`,
  o `--url` con `--sha256`, como las escribe la sección 4.1. Después la
  resuelve y la descarga como un build; si no puede, `tondo.toml` queda como
  estaba. Un alias que el proyecto ya tiene es un error. `tondo remove
  <alias>` la quita y vuelve a escribir `tondo.lock`.
- `tondo add`, `tondo remove` y `tondo update` reciben un script donde
  reciben un proyecto, como todo comando que recibe `--project`: `tondo add
  http --git <url> --tag v1.2.0 --project deploy.to` escribe su línea tras
  las demás de su cabecera, o tras el shebang, y la descarga. Con `--dev` es
  un error: un script no tiene dev-dependencies. `tondo fmt` deja las líneas
  de dependencia de un script donde y como están (21.4 del lenguaje).
- `tondo fix` aplica las reparaciones `safe` de los diagnósticos (22.4 del
  lenguaje) a los archivos del programa, las que no se tocan entre sí, y
  comprueba de nuevo; da `1` si sigue sin compilar. Entre ellas están los
  imports que faltan, en orden, y quitar los que no se usan.
- `tondo clean` vacía la caché de builds (sección 6); con `--all`, también
  los repositorios y archivos descargados, que el siguiente build descarga
  de nuevo. Lo que no tiene un nombre de la caché se queda, como la cuenta y los
  certificados de `std.acme`, y lo dice. Con `--list` no vacía nada: dice qué
  ocupa cada parte de la caché, de la mayor a la menor, qué es, si cuenta para el
  límite de los builds y si `clean` la vacía sin `--all`, y lo que los builds
  suman frente a ese límite.
  Con `--json`, `dir`, `total`, `parts` (`part`, `bytes`, `what`, `counted` y
  `cleaned`), `builds` y `limit`; `tondo mcp` lo ofrece con `list` en `clean`.

### 7.15 Perfiles

`tondo profile` dice dónde gasta un programa su tiempo de procesador o sus
instrucciones, qué memoria asigna y retiene, o dónde están sus tareas, nombrado como en
`counters` (7.5) o uno que arranca tras `--` y compila como `run`:

- `--cpu`, por defecto: las muestras de cada milisegundo de procesador de
  7.5, hasta que el programa termina, pasa `--duration` o llega Ctrl-C. El
  programa que arranca no cuenta su memoria, que cambiaría lo que mide.
  Cada muestra cuenta el tiempo de procesador que su hilo tomó desde su
  muestra anterior, por el reloj del hilo, de modo que el perfil cuenta el
  tiempo que el programa tomó aunque el sistema despierte al muestreo más
  tarde de lo pedido; su línea dice cuántas muestras tomó y cuánto tiempo
  cuentan, y la de un perfil sin ninguna, por qué.
- `--instructions`, en Linux: una muestra de cada millón de instrucciones que
  ejecuta cada hilo, contadas por el sistema (`perf_event_open`), con los
  mismos límites que `--cpu`. Lo que mide no lo cambia la carga de la
  máquina, como el tiempo. Donde el sistema no deja al programa contar sus
  instrucciones, lo dice y propone `--cpu`.
- `--memory`: las muestras de memoria de 7.5, la viva y todo lo que asignó
  cada pila desde que empezó a muestrear, al terminar `--duration` o
  Ctrl-C, o al acabar el programa. Cada muestra cuenta como las
  asignaciones y bytes que representa, `1 / (1 − e^(−n / 512 KiB))` de ellas.
- `--tasks`: dónde está cada tarea, como en `dump`, al terminar `--duration`, o
  en cuanto se pide sin él en un programa que ya corre; uno que arranca la
  orden pide `--duration`, pues al empezar solo tiene `main`.

Escribe el perfil en el formato de pprof (`profile.proto`), comprimido con
gzip, en `<output>` o en `<programa>-<pid>.<cpu|instructions|memory|tasks>.pprof`, que
leen `go tool pprof`, speedscope, Pyroscope y Datadog. Cada marco tiene su
función, su archivo y su línea, también el más interno de una muestra: el
compilador guarda, junto a la tabla de llamadas de las trazas, dónde empieza
el código de cada línea de cada función, sin coste al ejecutar. Los tipos de
muestra son `samples` y `cpu` (nanosegundos), o `instructions` en uno por
instrucciones; `alloc_objects`,
`alloc_space`, `inuse_objects` e `inuse_space`, este el primero que se
muestra, o `alloc_space` en el perfil de un test o de un benchmark, que no
tiene memoria viva, y `region_objects` y `region_space`, lo que asignó cada
pila en regiones, muestreado aparte del heap y al mismo ritmo, de modo que
`--sample region_objects --lines` da las líneas que más asignan en regiones;
y `tasks`. Las muestras de CPU y las de instrucciones llevan la etiqueta
`thread`, y las de tareas, `state`; las de CPU y las de instrucciones llevan también los labels de la tarea que
corría (`profile.withLabels`, 14.26 de la librería estándar). En un perfil de
memoria, el asignador y su muestreo no cuentan como marcos: el más interno es
lo que pidió la memoria. El mapping del programa empieza donde se cargó, así
que una dirección menos ese inicio es la del archivo del programa; la de un
marco es la siguiente a su instrucción, como la de retorno de los marcos que
lo llamaron, también la del más interno.

`tondo profile show <profile>` lee un perfil de pprof, de Tondo o no: el
tipo de muestra que el perfil muestra primero, u otro con `--sample`, en
total y por función, `--top` de ellas (20 por defecto), cada una con lo
suyo (`flat`, donde la muestra está) y con lo que llama (`cum`). Con
`--lines`, por línea: lo suyo de una línea es lo que gasta la línea más
interna del código del programa de cada pila, con lo que llama del runtime
y de la librería estándar, así que señala el programa; con su texto cuando
el archivo está. Bajo cada línea del programa va lo que su build hizo de ella,
como lo dice `tondo optimizations` (7.18): hasta seis observaciones, y cuántas
más hay. Las lee de las fuentes de aquí, del proyecto del directorio actual o
del archivo que nombra el perfil, y solo si son las del build: el ejecutable
que se perfiló guarda el hash de cada archivo y cómo se compiló (7.5). Si ya no
está, no lo guarda, es un build de depuración, que el optimizador deja como
está escrito, o un archivo cambió desde el build, dice por qué no las da en
lugar de dar las de otro código. Las líneas de la librería estándar y del
runtime no llevan: lo que importa de ellas se dice en la llamada del programa.
`--html <path>` escribe además un flame graph en un archivo
HTML sin scripts: cada función, una caja tan ancha como su parte sobre la de
quien la llamó, cuyo título dice cuánto, y la tabla de funciones. Con
labels, dice además cuánto tomó cada valor de cada uno, salvo `thread`. Con
`--json`, `tondo-profile-show-0.1/1` (7.12): cada línea lleva en `remarks` las
suyas, cada una como en `tondo optimizations --json`, y `no_remarks` dice por
qué no hay, o es `null`. `tondo mcp` las da bajo cada línea en `profile` y
`profile_show`, y el editor al pasar sobre una línea de un perfil.

`--asm [<función>]` baja de la línea a la instrucción: da el código máquina de
la función, la que nombra o, sin nombre, la que más tomó con su propio
código, cada instrucción con su parte de lo que tomó la función y la línea
del programa de sus muestras, como `tondo asm` (7.19) pero de lo que corrió.
Lo lee del archivo del programa que se perfiló, que debe seguir siendo el
mismo, por su tabla de símbolos; uno sin símbolos, o hecho de nuevo, es un
error. Una muestra cae a menudo en la instrucción que sigue a la lenta, que
espera su resultado, como el almacenamiento tras una raíz cuadrada: señala
la zona más que la instrucción. No va con `--lines` ni con `--html`. `tondo
mcp` lo ofrece en `profile_show` con `asm`, y el editor como *Show the Hot
Instructions of the Profile* tras mostrar uno.

### 7.16 `tondo model`

`tondo model [<proyecto>] <función>` comprueba una máquina de estados del programa
sin modelo que escribir (biblioteca 14.43): una función `fn(estado: S, evento: E): S`,
o `S ! X`, con `E` un enum de su módulo. Escribe en el archivo de tests de su
archivo `test <función>IsAStateMachine`, que llama a `model.machine` con un estado
inicial hecho a partir del tipo de `S` (el primer valor de cada parte: `false`, `0`,
`""`, `none`, la primera variante), y lo ejecuta. Si el test ya está, lo ejecuta tal
como lo dejó el programa. Con `--json` da el archivo, el test, su estado y sus
modelos como el informe de `tondo test`. El editor lo ofrece como lente sobre cada
función que es una máquina de estados, y `tondo mcp` como la herramienta `model`.

### 7.17 Variables del entorno

Un programa de Tondo lee del entorno estas variables una sola vez, al arrancar, antes
de que corra nada suyo: cambiarlas después, con `env.set`, no cambia lo que hace el
runtime. Las primeras las pone quien ejecuta el programa; las demás las pone `tondo`
para los programas que lanza, y el runtime saca algunas del entorno al leerlas, para
que no las hereden sus hijos. `TZ`, `HOME` y `XDG_CACHE_HOME` son las del sistema y
significan lo de siempre.

| Variable | La pone | Qué hace |
| --- | --- | --- |
| `TONDO_DIAGNOSTICS` | Quien lo ejecuta | `1` atiende a las herramientas en un socket y cuenta para ellas (7.5); `0` no, ni en un build vivo. |
| `TONDO_DUMP` | Quien lo ejecuta | El directorio de los volcados, y con ella un volcado con `kill -QUIT` y los eventos que guarda; `stderr`, los volcados en la salida de error, para los logs; `off` o `0`, ningún volcado de un fallo; sin ella, el de un fallo en la caché del usuario. |
| `TONDO_DUMP_WHEN` | Quien lo ejecuta | Con `TONDO_DUMP`, cuándo se vuelca solo y sigue, como `every=5m` o `memory=90%`. |
| `TONDO_DUMP_VALUES` | Quien lo ejecuta | `off`, o lo que no sea `on`, deja los valores fuera de un volcado. |
| `TONDO_DUMP_COMMAND` | Quien lo ejecuta | Un comando de `sh` que recibe cada volcado escrito, con su ruta en `TONDO_DUMP_FILE`. |
| `TONDO_PANIC_FORMAT` | Quien lo ejecuta | `json` da en stderr un fallo como JSON. |
| `TONDO_HEAP_RATE` | Quien lo ejecuta | Los bytes entre dos muestras del heap. |
| `TONDO_CHECKS` | Quien ejecuta el programa o `tondo test --checks` | Al arrancar, `1` activa `TONDO_HEAP_CHECK=1`, `TONDO_CHECK_LIFETIMES=1`, `TONDO_CHECK_SCHEDULER=1`, `TONDO_WAKES=1` y `TONDO_LOCK_ORDER=fail` sin recompilar. Prevalece sobre los valores individuales y conserva el límite de `TONDO_HEAP_CHECK_BLOCKS`. El planificador no se comprueba cuando se elige el orden de las tareas, se graba la ejecución o se reproduce. Los demás controles siguen activos. La opción no introduce pausas ni elige un orden ni inicia una grabación. |
| `TONDO_LOCK_ORDER` | Quien lo ejecuta | Si mira en qué orden toman las tareas los locks: `fail` falla donde se cierra un ciclo, `off` no mira, otro valor lo dice en stderr. |
| `TONDO_WAKES` | Quien lo ejecuta | `1` guarda las últimas esperas y despertares de cada tarea para un volcado y, de las tareas que esperan algo del programa, que es todo menos el tiempo y la entrada o salida, y de las que perdieron un despertar, para `tondo blocked`. |
| `TONDO_VERSIONS` | Quien lo ejecuta | `0` corre el código del nivel del build y no las versiones de sus funciones para uno mayor (7.8), como en un procesador sin ese nivel. |
| `TONDO_WORKERS` | Quien lo ejecuta, y `tondo test --workers` | Cuántos workers corren a la vez el código del programa, de 1 a 1024, en vez de uno por procesador; como siempre, uno que espera una llamada larga de C se reemplaza, y junto a uno que lleva más de dos intervalos cortos en la misma tarea mientras otras esperan se pone otro hasta que la suelta (lenguaje 16.14). |
| `TONDO_CACHE_DOMAINS` | Quien lo ejecuta | `0` toma todos los núcleos como un dominio: los workers no se quedan entre los núcleos que comparten una caché. Un número de 2 a 16 reparte los núcleos en tantos dominios de números consecutivos, como en una máquina de tantas cachés: los casos que necesitan varios dominios lo dan en cualquier máquina. |
| `TONDO_ZONES` | Quien lo ejecuta | `builtin` usa las zonas horarias que lleva el programa y no las del sistema. |
| `TONDO_CHECK_SCHEDULER` | Quien lo ejecuta, y los casos del toolchain en su paso de depuración | `1` hace que el runtime compruebe mientras corre lo que el planificador promete (16.14 del lenguaje), contando en miradas propias de un milisegundo: una regla rota termina el programa con el pánico `P0020` y su volcado; sin efecto con `--schedules`, en una ejecución grabada y en su reproducción, donde una sola tarea corre a la vez y no se añaden workers, por diseño. |
| `TONDO_CHECK_LIFETIMES` | Quien lo ejecuta, y los tests del toolchain | `1` da a las regiones memoria que no se vuelve a usar y la hace ilegible cuando la región acaba: un valor que la sobrevive falla al leerse, con dónde. |
| `TONDO_HEAP_CHECK` | Quien lo ejecuta, y `tondo test --heap-check` | `1` da a cada bloque del heap páginas propias que no se vuelven a usar y las hace ilegibles cuando se libera: el primer toque de un bloque liberado detiene el programa, con la pila que lo tocó y la que lo liberó. |
| `TONDO_HEAP_CHECK_BLOCKS` | Quien lo ejecuta | Con `TONDO_HEAP_CHECK`, cuántos bloques vivos comprueba, 65.536 si falta; los que pasan de ahí van al asignador sin comprobar, y lo dice una vez. |
| `TONDO_DEBUG` | `tondo debug`, el editor y un programa depurado a los hijos que sigue | `1` espera al depurador antes de `main`. |
| `TONDO_TRACE` | `tondo trace` | `1` traza desde el principio; `cpu` muestrea el procesador sin contar la memoria. |
| `TONDO_RACE` | `tondo test`, salvo con `--bench`, y `tondo debug` de un test | `1` busca actualizaciones perdidas. |
| `TONDO_LIVE_HOLD` | `tondo run --watch` y las sesiones de las herramientas | `1` retiene un pánico hasta que cambia el código o hasta que termina el proceso que arrancó el programa, y entonces el pánico lo termina. |
| `TONDO_RT_CHECK_LEAKS` | Los tests del toolchain | Cuenta los objetos vivos al terminar el programa. |
| `TONDO_RT_RECORD` | `tondo run --record` y `tondo test --record` | El archivo donde graba la ejecución. |
| `TONDO_RT_RECORD_CHILDREN` | Un programa grabado | El directorio de la grabación del padre, entre la que un hijo graba la suya. |
| `TONDO_RT_RECORD_LAST` | `tondo run --record` | Los milisegundos de la ejecución que guarda la grabación, los últimos. |
| `TONDO_RT_RECORD_HOLD` | `tondo run --record` | Cuánto espera a un depurador una ejecución grabada. |
| `TONDO_RT_REPLAY` | `tondo debug --replay` | La grabación que reproduce. |
| `TONDO_RT_SHOWN_FROM` | `tondo debug --replay` | La sonda desde la que una reproducción muestra lo que escribe el programa. |
| `TONDO_RT_SCHEDULE` | `tondo test --schedules`, `tondo run --record` y su reproducción | La semilla, en hexadecimal, del orden en que corren las tareas. |
| `TONDO_RT_STALLS` | Los casos del toolchain, con `TONDO_CASES_STALLS` en su paso de depuración | Una semilla: con `TONDO_CHECK_SCHEDULER`, el runtime detiene un hilo a la vez donde la semilla dice: el monitor antes de mirar o entre leer la cuenta de un worker y marcarlo, un worker que tomó una tarea de la cola común o de otro worker antes de correrla, un worker que vuelve de una llamada de C en la que otro corría en su lugar antes de devolver a ese otro, un trabajo del host que acabó antes de dar su resultado a la tarea que lo espera, una tarea que acabó las etapas de un proceso antes de mirar si se recogieron, un worker que, con tareas en la cola, tomó la espera de los eventos de la red antes de mirarlos, una tarea que empieza otra bajo límites, ya tomadas sus plazas, antes de mirar si debe parar, una tarea despertada por la plaza que esperaba, antes de intentar tomarla otra vez, una tarea que para en un breakpoint, ya dicho a su herramienta, antes de esperar a que le diga, un hilo del runtime que acabó su trabajo, antes de dejar de contarse entre los que conoce quien busca un deadlock, una tarea cuya sentencia corrió SQLite, antes de preguntar si terminó la transacción, el hilo principal, acabadas las tareas de un programa que termina antes de tiempo, antes de decirlo, una tarea que pide a SQLite que pare una sentencia, vista en marcha, antes de pararla, un worker que, en uno de cada 61 turnos, va a poner una tarea suya en la cola común, antes de ponerla, una tarea que suelta un lock que otras esperan, antes de despertarlas, la tarea principal, antes de registrar un contexto del programa, un hilo que esperó el fin de una parada del programa, antes de entrar en código Tondo, el trabajo que copia un cuerpo de HTTP sobre un archivo, antes de su primer byte, y una colección que soltó el último `Join` de una tarea, antes de dárselo; de 5 a 50 ms, tres veces cada hilo como mucho. Sin `TONDO_CHECK_SCHEDULER`, nada. |
| `TONDO_RT_STALLS_NOTE` | Los tests del toolchain | Con `TONDO_RT_STALLS`, un directorio: el monitor deja en él un archivo vacío, `marking`, al detenerse antes de marcar un worker, y otro, `refused`, cuando bajo el lock no marca ninguno; con `TONDO_RT_STALLS_HOLD`, el de la retención. Una ejecución grabada deja `kept` cuando guarda una señal para el turno de su worker. |
| `TONDO_RT_STALLS_HOLD` | Los tests del toolchain | Con `TONDO_RT_STALLS_NOTE` y, salvo en una ejecución grabada, `TONDO_CHECK_SCHEDULER`, uno de los puntos de `TONDO_RT_STALLS`, `look`, `mark`, `take`, `leave`, `give`, `kill`, `pick`, `place`, `woken`, `told`, `end`, `ended`, `turn`, `cleaned`, `ask`, `own`, `unlock`, `contexts`, `gate`, `copy` o `handed`, en su orden, y una pasada, como `place 2`: el hilo que hace esa pasada por el punto, contadas las de todos los hilos, deja en el directorio un archivo vacío con el nombre del punto y se queda ahí, con su tarea a un lado como la que retiene una herramienta, hasta que el test quita el archivo. Sin `TONDO_RT_STALLS`, no detiene nada más. |
| `TONDO_RT_ORDER` | `tondo test --schedules all` | Las elecciones de la ejecución. |
| `TONDO_RT_ORDER_OUT` | `tondo test --schedules all` | Dónde dice la ejecución lo que hizo, para la siguiente. |
| `TONDO_TEST_PLAN` | `tondo test` | El archivo de los tests que corre. |
| `TONDO_TEST_NONCE` | `tondo test` | Lo que marca las líneas del informe de los tests. |
| `TONDO_TEST_SNAPSHOTS` | `tondo test` | El archivo de las instantáneas. |
| `TONDO_TEST_UPDATE` | `tondo test --update-snapshots` | Graba de nuevo las instantáneas. |
| `TONDO_TEST_COVERAGE` | `tondo test --coverage` | El directorio de las cuentas de cobertura. |
| `TONDO_TEST_BENCH` | `tondo test --bench` | Los segundos que mide cada benchmark. |
| `TONDO_TEST_PROFILE` | `tondo test --profile` | `cpu:` o `memory:` y el directorio de los perfiles de los tests. |
| `TONDO_TEST_FUZZ` | `tondo test` | El archivo de las entradas que prueban los tests de fuzzing. |
| `TONDO_FUZZ` | `tondo test --fuzz` | El test de fuzzing que busca y sus límites. |
| `TONDO_FUZZ_REPLAY` | `tondo test --fuzz` | Las entradas que prueba al reducir una que falla. |
| `TONDO_META_STEPS` | El compilador, para un programa que corre al compilar | Sus pasos. |
| `TONDO_META_MEMORY` | El compilador | Sus bytes. |
| `TONDO_META_REQUEST` | El compilador | El archivo de su petición. |
| `TONDO_META_RESPONSE` | El compilador | El archivo de su respuesta. |

### 7.18 `tondo optimizations`

`tondo optimizations` dice qué hace un build de release con el código propio
del programa, sin generarlo: en cada sitio, qué llamadas copia en su lugar y
cuáles deja como llamadas, y por qué; qué textos y closures hace en el frame,
sin el heap, y qué retiene en el heap a los demás; qué más hace en el heap:
los arrays cuyos valores no son todos constantes (uno de constantes va en los
datos del programa), los mapas y los sets, los slices, que copian su parte,
la caja de un valor cuyo tipo se contiene a sí mismo, y el cambio de un valor
que también tiene un parámetro, que se copia, y por qué la función no lo
toma; qué comprobaciones de
límites y de desbordamiento quita y cuáles deja en un bucle, donde cuestan
más; y qué productos y divisiones hace sin multiplicar ni dividir. Sirve para
ver, antes de medir, por qué un código asigna o comprueba más de lo que se
espera, y qué cambio lo evitaría.

~~~text
$ tondo optimizations
src/main.to:6:9: `total += values[i]` keeps its overflow check, in a loop (in main, sum)
src/main.to:6:18: `values[i]` stays within its array: no bounds check (in main, sum)
src/main.to:15:5: `fib(n - 1)` stays a call of `fib`: the function calls itself (in fib)
src/main.to:28:21: `"{round * 1000}"` is made on the heap: it is copied to `label` (in main)
~~~

- El argumento es un proyecto o un archivo, como el de `tondo build`. Un
  programa con errores da sus diagnósticos y termina con estado 1.
- Cada línea da el sitio, la primera línea de su código, lo que se hizo, en
  inglés como los demás textos del compilador, y las funciones en cuyo código
  está: la suya y aquellas en las que se inlineó. Van en el orden del código,
  y solo las del código del programa, no las de sus dependencias ni de `std`.
  Del código de la biblioteca que se copia en el del programa dice, en la
  llamada del programa que lo trae, lo que hace en el heap y dónde pone una
  región lo que llega al código del programa; lo que la biblioteca hace por
  el camino y suelta dentro de la llamada lo dice con `--kind region`.
- Lo que se hace en una copia de un sitio y no en otra, de un bucle
  desenrollado o de un código inlineado dos veces, se dice como no hecho si
  es la llamada que queda, el heap, el bucle de una vuelta, el array que
  crece, el elemento que cuenta o la longitud que se lee en cada vuelta; una comprobación que una copia quita y
  otra deja se dice de las dos, como la que quita.
- Cada cosa es de un tipo, su `kind`: `inlined` o `call`, `frame` o `heap`,
  `unchecked` o `checked`, `arithmetic`; `unrolled` o `looped`, un bucle
  contado que corre cuatro vueltas a la vez, o por qué una; `reserved` o
  `grown`, un `push` cuyo array toma antes del bucle sitio para cada vuelta,
  o un `x = []` de un array, `x = Deque[T]()` de un deque, `x = [:]` de un
  mapa o `x = Set[T]()` de un conjunto, que lo vacía donde está y le deja su
  sitio para lo que después se le añade, si nada más lo tiene y ese sitio no
  pasa de 64 KiB; o por qué crece al empujarlo; `lent` o `counted`, un elemento que un
  bucle lee y no cuenta, pues su array lo tiene, o por qué cuenta; `given` o
  `retained`, un argumento de una función que lo toma, la que lo copia en un
  local que luego cambia o lo devuelve cambiado: se le da sin contarlo
  cuando quien llama ya no lo lee, o se cuenta antes, y dice por qué: dónde
  se lee después, o quién más lo tiene; y
  `hoisted` o `reloaded`, la longitud de un texto o un array que un bucle
  lee una vez, antes del bucle, porque el bucle no puede cambiarlo, o por
  qué la lee en cada vuelta. Un sitio que una región toma en todas sus
  copias no es de `heap`: su cosa de `frame` dice por qué el marco no lo
  toma, como "no se hace en el marco: se copia". `--kind <tipo>` da solo las de ese
  tipo, como `heap` para ver dónde asigna; uno que no existe es un error del
  toolchain (estado 3).
- `region`: dónde va lo que asigna cada sitio, en una región, memoria que
  un marco toma moviendo un puntero y devuelve entera al terminar, o en el
  heap. Una región no guarda lo que cada vuelta de un bucle hace y la
  siguiente ya no necesita, salvo lo que deja atrás un valor que crece en
  su sitio, que no pasa de su tamaño. Un array, un deque, un mapa o un conjunto que el bucle vacía, con
  `x = []`, `x = Deque[T]()`, `x = [:]`, `x = Set[T]()` o `x.clear()`, y
  vuelve a llenar sigue donde iría sin vaciarse, y en una región guarda su
  sitio sea cual sea. Va en la región de la función que lo hace si nada lo
  guarda más allá de la llamada, aunque lo guarde de una vuelta a otra un
  array o un deque al que el bucle solo añade con `push` o `pushFront`, o
  que vacía así y vuelve a llenar, pero no lo que un mapa o un conjunto
  guarda de una vuelta a otra, que se queda en el heap, o aunque sea el
  texto que el bucle amplía en su sitio, `x = "{x}..."`, si mientras crece
  no lo guarda nada más que su variable y esos arrays, o en la de una vuelta
  de un bucle si no sobrevive a la vuelta, o solo la sobrevive por una
  salida del bucle que no vuelve a él, como la de un `?` o un `return`, pues
  la región de una vuelta se vacía al volver a la cabeza del bucle y se deja
  al volver la función,
  y nombra el bucle por su línea; en una que le da quien la llama
  si la función solo lo devuelve, nuevo, y quienes lo toman tampoco lo
  guardan, y si unas llamadas lo sueltan y otras lo guardan, en una copia
  de la función para las primeras, y nombra unas y otras, salvo lo que la
  función hace en cada vuelta de uno de sus bucles, que esa región guardaría
  hasta que acaba la de quien la llama: va en ella solo lo que la región de
  la función tomaría para todo el bucle, un array que el bucle solo amplía
  con `push`, lo que solo esos arrays guardan de una vuelta a otra y un
  texto que crece en su sitio, `x = "{x}..."`, que dejan atrás a lo sumo
  su propio tamaño, y lo que se hace solo en una salida del bucle que no
  vuelve a él, una vez por llamada, y la función no pasa esa región a una
  llamada que hace en cada vuelta de un bucle; o se queda en el
  heap, y dice por qué: se guarda en lo que la función recibió, en el
  estado de un lock o en un `Ref`, lo captura un closure, se envía, va a
  una tarea o a C, lo guarda una función a la que se pasa, y no una que
  solo lo devuelve, como `sorted` un array de menos de dos elementos,
  cuyo resultado se sigue en su lugar, la función lo devuelve con lo que
  recibió, o con un valor que también guarda, y nombra el código que lo
  guarda, una tarea lo da como su resultado, y nombra su `spawn`,
  sobrevive a una
  vuelta del bucle en que se hace en algo que el bucle hace más que ampliar,
  como la variable que la vuelta siguiente reescribe, se hace en cada
  vuelta de un bucle para la región que le da quien la llama, y nombra el
  bucle, lo devuelve una función a la que se llama en cada vuelta de un
  bucle, y nombra a quien la llama así, contiene un valor que
  su región no hizo, contiene un objeto del runtime, que un valor de una
  región nunca soltaría, se cambia de un modo que una región no toma aún, como
  un mapa que cambia más que con sus inserciones, sus borrados, `x = [:]`,
  `x.clear()` y los valores de sus entradas, un array que cambia más que con
  `push`,
  `pop`, `x = []`, `x.clear()` y la escritura de sus elementos o un deque que
  cambia más que con `push`, `pushFront`, `pop`, `popFront`,
  `x = Deque[T]()`, `x.clear()` y la escritura de sus elementos, y nombra el
  cambio, se vacía con `x = []`, `x = Deque[T]()`, `x = [:]`,
  `x = Set[T]()` o `x.clear()` en `main`, en una función que se exporta o en
  el cuerpo de una tarea, donde el pase no lo
  pone en una región, que duraría lo que el programa o la tarea, y nombra la
  función, se pasa
  a una función del runtime cuyo código aún no se ha leído, y la nombra,
  o es de una clase que una región no toma aún, y la nombra: una región
  toma arrays, cajas, los closures que guarda un valor, como los de los
  adaptadores de un iterador, si no capturan un valor con cuenta de
  referencias, como un texto o un array, los objetos del runtime guardados
  solo por variables, como un fichero abierto, un lector o un buffer, que
  se sueltan donde se soltarían en el heap, arrays que crecen con `push`,
  pierden el último con
  `pop` y cambian en su sitio sus elementos, uno a uno o por tramos, como
  hacen `sort()` y `reverse()`, mapas y sets, que crecen con
  sus inserciones, pierden entradas y cambian en su sitio los valores de
  sus entradas, deques, que crecen por los dos extremos, pierden el
  primero o el último y cambian en su sitio sus elementos, los textos que
  hace una
  interpolación, también el que crece en su sitio, como `x = "{x}..."`, que
  dobla su espacio en la región y, pasado un mebibyte, crece en un trozo
  propio de ella como un bloque del heap, y al que una ampliación en su
  sitio puede hacer crecer después le da el espacio que le daría el bloque
  del heap, para que crezca por los mismos pasos y `testing.allocations`
  cuente lo mismo, lo que dice con `with room an append grows into`, los
  slices de un array o de un texto, `a[i:j]` y `slice(inicio, fin)`, que
  copian su parte en ella, y los
  textos y arrays que hacen las operaciones del runtime y de la biblioteca,
  como `split`, `replace`, `fs.readText`, `concat` o `sorted`. Una función
  que devuelve un texto que puede ser parte de una colección que ella hizo,
  como la palabra que más se repite entre las piezas de un `split` que
  cuenta un mapa, lo copia al volver, si solo esa vuelta saca la colección
  de su región, y lo dice con `is copied out at its return`: la colección y
  lo que guarda sus partes se quedan en la región, y la vuelta cuesta la
  copia del texto, una asignación más que en el heap; un literal que devuelve
  no se copia, ni un texto de hasta siete bytes, que va en su palabra. Un
  valor en una región
  no es una asignación para los contadores, los perfiles de memoria ni las
  asignaciones de un benchmark: la región pide su memoria por trozos. Los
  builds de depuración y los vivos no usan regiones, ni uno con
  `--no-lifetimes` en `run`, `build`, `test`, `asm` o `size`, o con
  `lifetimes = false` en el `[build]` del `tondo.toml` raíz, que es otro build
  en la caché y pone en el heap lo que el programa hace y suelta: para seguir
  con un programa al que una región da un resultado erróneo mientras se
  arregla, o para compararlo con y sin ellas.
- `--function <nombre>` da solo lo de las funciones cuyo nombre lo contiene,
  y lo que se dice de un lugar escrito dentro de ellas, vaya donde vaya su
  código, como la copia de una función que llama a sus closures.
- Una llamada que se queda llamada dice al final cuántos sitios de la
  función que llama, y de las que esta llama, cada una una vez, hacen
  valores en el heap, en regiones suyas y en la región que le da quien la
  llama: `…; 2 places in it make values on the heap and 4 in regions of its
  own`, y nada si no hacen ninguno. Son sitios del código, no asignaciones de
  una ejecución; lo que un nativo asigna por dentro no es código que la vista
  lea, y una llamada a través de un valor de función no nombra función. Con
  `--json`, `places` da las tres cifras: `heap`, `regions` y `caller`.
- `--into <función>` abre una función de la librería estándar o de una
  dependencia, por su nombre como lo da la línea de una llamada,
  `json.whole[Config]`, o como lo escribe el programa, `json.decode`: dice de
  su propio código, en sus sitios, lo que dice del código del programa, y
  nada más; una que el build no tiene es un error del toolchain (estado 3),
  y no va con `--against` ni con `--compiler`.
- `--tests` lee el código de los tests y los benchmarks del proyecto, como
  `tondo test --bench` lo compila, en vez del programa: los benchmarks son
  tests (10 de testing). `asm --tests` hace lo mismo.
- `--against <revisión>` compara con lo que hace un build de release del
  código de esa revisión de git, que extrae como `tondo test --against` (10.4
  de testing): da lo que solo tiene ella, bajo `only in <revisión>`, y lo que
  solo tiene el código, bajo `only now`, o que no cambió nada. Un sitio se
  reconoce por su archivo, su código, su tipo, su texto y sus funciones, no
  por su línea, que un cambio mueve. Para revisar lo que un cambio del
  compilador o del programa hace a su código antes de medirlo.
- `--compiler <tondo|revisión>` compara igual con lo que otro `tondo` hace
  del mismo código, uno que tenga `optimizations --json`, o el de una revisión
  del repositorio de tondo (sección 7.19): para ver qué hizo un cambio del
  compilador en un programa.
- Con `--json` da `tondo-optimizations-0.1/1` (sección 7.12): `kind` es lo
  que mira una herramienta; `text` es para leer, y `source`, el código del
  sitio.
- `tondo mcp` lo ofrece como la herramienta `optimizations` (sección 7.9).

### 7.19 `tondo asm`

`tondo asm` da el código máquina que hace un build de release de una
función, para esta máquina, sin enlazarlo: cada instrucción bajo la línea del
programa de la que es, con lo que `tondo optimizations` dice de esa línea, y
lo que llama o lee cuando una relocation lo nombra. Para ver qué cuesta un
bucle instrucción a instrucción: un check que queda es su salto, un
desenrollado sus copias, una llamada al runtime su nombre.

~~~text
$ tondo asm sum
sum (1272 bytes, 17 of them constants)
      0  push rbp
src/main.to:6  total += values[i]
        ; `total += values[i]` keeps its overflow check, in a loop
     64  mov r8, qword [rdi + rdx * 8 + 0x20]
     69  add rax, r8
     6c  jo $+0x241
...
~~~

- El argumento opcional es un proyecto o un archivo, como el de `tondo
  build`, y el segundo, la función: las que se llaman así, o si ninguna, las
  que contienen el nombre en el suyo, como `said` las instancias de
  `said[Int]`; o `--all`, todas las del código del programa, no las de sus
  dependencias ni de `std`; con `--reached`, también lo demás que el
  programa alcanza y tiene código: las instancias de `std` y de sus
  dependencias, y la glue que el compilador genera para sus tipos, que se
  nombra por lo que hace y el tipo del que es, como `release of
  Map[String, Value]`, y se pide por ese nombre. Una función sin código propio, porque se inlinea en cada
  llamada, o que no existe, es un error del toolchain (estado 3).
- El código de las instrucciones es el de esta máquina, x86-64 o arm64; las
  constantes que Cranelift deja tras ellas no se desensamblan, y la cabecera
  dice cuántos bytes son.
- En la línea de cada bucle sin otro dentro, la primera observación dice
  cuántas instrucciones corre una vuelta por su camino común, de la cabeza del
  bucle a ella otra vez por los bloques que no son fríos, sin el pánico de un
  check ni el crecer de un array, y cuántas de ellas son checks, saltos a un
  bloque frío, y llamadas: `a turn of the loop runs 14 instructions on its
  common path: 2 checks and no call`. Si sus ramas dan caminos distintos, da
  la menor y la mayor cuenta y como mucho cuántos checks y llamadas. Un bucle
  que corre cuatro vueltas a la vez dice lo que corren las cuatro, en cada
  versión que hicieron los pases, y, aparte, lo que corre una de las últimas:
  la del bucle más pequeño de su línea, que las de cuatro doblan. La línea es la del bucle en el programa, o
  la primera del código del programa en él, como la de un `for` sobre un
  iterador de la librería estándar.
- `--clif` añade el IR de Cranelift de la función antes y después de que su
  optimizador lo cambie, donde se ve si una regla `Tondo:` del generador de
  código (`vendor/`) se aplicó.
- `--against <revisión>` compara con el código de esa revisión de git,
  extraída como en 7.18, función a función: da un diff de sus instrucciones,
  ` ` iguales, `-` solo de la revisión y `+` solo de ahora, con la distancia
  de los saltos fuera, que mueve el código de antes, y una llamada por lo que
  llama; o que el código es el mismo; y cuántas funciones cambiaron y
  cuántas no. Con `--all` compara también lo que `--reached` añade: tras
  las funciones del programa, las instancias de `std` y de las
  dependencias que cambiaron, contadas por módulo y nombradas cada una con
  sus instrucciones antes → después, y la glue igual; el nombre abre su
  diff, como `tondo asm app prelude.mergeSort[UInt] --against main`.
- `--rules` añade las reglas de ISLE que Cranelift aplicó a la función, cada
  una con su término, dónde está, cuántas veces, y marcadas las de Tondo
  (`Tondo:` en `vendor/`). Solo un `tondo` construido con su feature `rules`,
  `cargo build --release -p tondo --features rules`, las cuenta, pues cada
  regla paga entonces su registro; otro lo dice, como error del toolchain
  (estado 3).
- `--compiler <tondo>` compara igual con el código que otro `tondo`, uno que
  tenga `asm`, hace del mismo programa: con `--all`, demuestra que un cambio
  del compilador no cambia el código, o dice qué funciones cambia. Con
  `--all` compara también lo de `--reached`, como `--against`; de un
  `tondo` anterior, que no lo lista, dice una vez cuántas funciones no
  listó.
- `--runtime <función>` da el código máquina de una función del runtime, tal
  como este `tondo` la enlaza en los programas: por su nombre, desmanglado, o
  por una parte del de unas pocas, ocho como mucho; lo que llama o lee se
  nombra por su relocalización. Con `--all`, todas las propias del runtime:
  sus entradas `tondo_rt_` y las funciones de su crate que no se inlinaron,
  no las de los crates que usa. Con `--compiler`, qué cambió en ellas desde
  el runtime de otro `tondo`: para probar que un cambio del runtime no cuesta
  nada donde no debe; con `--all`, el de cualquier `tondo` que tenga
  `asm --runtime`, por el archivo del runtime que deja en la caché al leer
  una función. No va con lo que es del programa: `--clif`, `--rules`,
  `--tests` ni `--against`.
- `--runtime --thread-locals` lee el código máquina de los objetos propios
  del runtime que este `tondo` enlaza, con lo que inlinan de los crates que
  usa, no el de esos crates, y lista cada uso de la dirección de un
  thread-local hecha antes de una llamada que puede cambiar la tarea de hilo
  (decisión 393): leer o escribir por ella, darla a una función que vuelve
  (una que nunca vuelve termina el programa), devolverla o guardarla fuera
  del marco, o darla a la llamada que puede cambiar de hilo. Una tarea que
  espera puede seguir en otro hilo, y esa dirección es entonces la del
  hilo que dejó. De cada uno da la función, el thread-local,
  dónde se usa, la llamada y su camino hasta `tasks::stacks::switch`; una
  llamada a `tasks::work::run`, que cambia a una tarea y vuelve en su hilo,
  no cuenta, ni una por un puntero. Termina con error si hay un uso que el
  runtime no permite, o un permiso que ya no nombra ninguno; los permitidos,
  cada uno con el estado del runtime que mantiene la tarea en su hilo, están
  en `crates/tondo/src/thread_locals.rs`. No sigue una dirección que pasa
  por la memoria del heap (guardarla ya es un uso), por registros de coma
  flotante o vectoriales, ni por una ranura del marco cuya dirección se
  toma. Una llamada por un puntero cuenta como una que puede cambiar de hilo
  solo por las funciones de `compiled` y de `indirect` del runtime, por las
  que pasan sus llamadas al código del programa y las suyas que pueden
  esperar (decisión 397); rechaza una función que puede cambiar de hilo cuya
  dirección se toma, salvo que una lista diga qué la mantiene a salvo. No
  sigue el drop de un objeto de un trait en una caja, que su vtable da y que
  según el valor puede ejecutar código del programa: lo cuenta. Lo arregla
  leer y cambiar el thread-local por funciones que nunca se inlinan. Solo va
  con `--json`, que da `thread_locals`, con `stale` (cada uso: `function`,
  `thread_local`, `at`, `call_at`, `path` y `allowed`), `unmatched`,
  `functions`, `reading` y `switching`.
- `--compiler` toma también una revisión del repositorio de tondo, donde se
  ejecuta, como `HEAD~1` o `main`: extrae sus archivos como `--against`, y
  construye su `tondo` en release una vez, con `cargo`, en la caché, donde lo
  usan después `asm`, `optimizations` y `tondo test --compiler` (10.4 de
  testing). `tondo compiler <tondo|revisión>` dice dónde está, construido si
  hace falta, para un script, como `bench/compile.to --old`; con `--json` da
  `tondo-compiler-0.1/1`, con `compiler`, el commit o la ruta, y `path`.
- Con `--json` da `tondo-asm-0.1/1` (sección 7.12). `tondo mcp` lo ofrece
  como la herramienta `asm`, y el editor como *Show the Machine Code of This
  Function*, de la función donde está el cursor.

### 7.20 A dónde va el tiempo de un build

`tondo build`, `check`, `run` y `test` toman `--timings`: tras compilar, en la
salida de errores, dicen cuánto tardó el build y cuánto cada fase que tuvo
tiempo: buscarlo en la caché, leer y comprobar el programa, bajarlo al MIR, sus
pases, el generador de código y el enlace. Luego, los archivos cuyas funciones
más tardaron en el generador de código, sumado el tiempo de cada una en su
núcleo, con cuántas funciones son, y las funciones que más, con su archivo:
diez de cada. Un build que vino de la caché lo dice, con el tiempo de buscarlo.
`check` dice solo lo suyo, y `run` lo dice antes de que el programa empiece.
Con `--json`, el JSON del comando lleva `timings`: `ms`, `cached`, `phases`
(`phase` y `ms`), `files` (`file`, `ms` y `functions`) y `functions`
(`function`, `file` y `ms`). Lo que sigue a `--` es del programa. `tondo mcp`
lo ofrece con `timings` en `build`, `check`, `run` y `test`.

### 7.21 `tondo size`

`tondo size [<proyecto>|<archivo.to>]` dice cuánto pesa el ejecutable de un build
de release, que hace aparte, y en qué: primero por partes, el código del
programa, el de sus dependencias, el de la librería estándar, el que añade el
compilador, el del runtime, los datos del programa (textos, arrays estáticos, lo
que `std.embed` guarda) y los del runtime, las tablas que leen las trazas, los
volcados y los depuradores, los nombres de los símbolos y el resto (cabeceras,
enlace dinámico, alineación), cada una con sus bytes y su parte del total; luego
las funciones que más pesan, con su archivo o el módulo del runtime. Lo que no
nombra ningún símbolo es del runtime: el compilador nombra todo lo que hace. El
código que una llamada inlinea pesa en la función a la que se copió.

- `--function <nombre>` da solo las funciones cuyo nombre lo contiene, y `--top
  <n>`, cuántas (20 por defecto). `--tests` pesa el ejecutable de los tests.
- `--static`, `--strip`, `--debug`, `--target` y `--cpu` lo construyen como
  `tondo build`. Sin los nombres de los símbolos, las partes son las del build
  con ellos y el total, el del que no los tiene.
- `--against <revisión>` construye también el código de esa revisión de git,
  como en 7.18, y da cuánto cambió el total, cada parte y las funciones que más
  cambiaron, con lo que tenían antes. En macOS, donde Mach-O no da el tamaño de
  un símbolo, los bytes de una función llegan al símbolo siguiente: las del
  runtime cuentan lo que haya entre medias, lo dice, y `--against` compara solo
  las del programa (`estimated` en el JSON).
- Con `--json`, `tondo-size-0.1/1`: `size`, `parts` (`part` y `bytes`) y
  `functions` (`function`, `place`, `part` y `bytes`); con `--against`,
  `against` (`ref` y `commit`) y `changes`, que da `before`, `size` y `change`
  del total, de cada parte y de cada función. `tondo mcp` lo ofrece como la
  herramienta `size`, y el editor como *Show What the Executable Weighs*.

## 8. Determinismo

Con las mismas fuentes, `tondo.toml`, `tondo.lock` y versión de compilador:

- la resolución de módulos y paquetes es idéntica;
- los diagnósticos tienen el mismo texto y el orden de 22.6;
- el orden físico de lectura de archivos no cambia ningún resultado.

En los diagnósticos, el path lógico de un archivo del proyecto es relativo a su
raíz, y el de un archivo de una dependencia empieza por el nombre de su paquete.

## 9. Errores del toolchain

Un `tondo.toml` o `tondo.lock` inválido, una dependencia que no se puede
descargar o verificar, un ciclo de paquetes o un proyecto sin fuentes son
errores del toolchain, no diagnósticos de fuente: se informan con el archivo y
la línea cuando existen y terminan con estado `3`, antes de lexear ninguna
fuente.

## 10. Límites de 0.1

El toolchain 0.1 no define:

- un registro de paquetes ni resolución de versiones semánticas;
- workspaces de varios paquetes;
- fuentes condicionales por plataforma;
- paquetes binarios, interfaces compiladas ni enlace dinámico entre paquetes.

Añadir cualquiera de ellos no puede volver no reproducible un build fijado por
`tondo.lock`.
