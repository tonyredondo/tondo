# Tondo: especificación del lenguaje y toolchain de testing

- **Estado:** borrador normativo en desarrollo; el compilador nativo implementa el núcleo (sección 16).
- **Edición objetivo:** Tondo 0.1.
- **Especificación base:** [Tondo 0.1](./TONDO_LANGUAGE_SPEC.md).
- **Formatos de tooling:** `tondo-test-report-0.1/1`,
  `tondo-test-list-0.1/1`, `tondo-test-events-0.1/1`,
  `tondo-junit-report-0.1/1`, `tondo-coverage-0.1/1`,
  `tondo-test-artifacts-0.1/1`, `tondo-snapshot-store-0.1/2` y
  `tondo-series-0.1/1`.

Esta especificación añade a Tondo las declaraciones `suite` y `test` y define
cómo el toolchain descubre, compila, ejecuta y reporta árboles estáticos de
tests. `suite` es un contenedor léxico con lifecycle compartido; `test` es
siempre una hoja ejecutable. Un núcleo sellado de `std.testing` permite registrar
logs y tags, fallar inmediatamente u omitir de forma explícita el nodo activo
sin exponer un contexto de test como valor. El runner resuelve ownership desde
CODEOWNERS, particiona y ordena ejecuciones de forma reproducible y exporta
reportes JSON o JUnit XML sin alterar el programa probado. Un glob portable
amplía la selección y retries explícitos pueden confirmar fallos intermitentes
en workers nuevos sin presentar un éxito posterior como un `passed` ordinario.
Un dominio temporal opt-in ejecuta suspensión, timers y deadlines contra un
reloj monotónico virtual, avanza únicamente bajo quiescencia demostrable y
permite observar fronteras temporales exactas sin `sleep` wall-clock. Repetición
proactiva, artefactos por intento y snapshots textuales complementan esa
evidencia sin introducir subtests dinámicos ni estado global. Interrupción
externa y cleanup asíncrono tienen fronteras explícitas para que el runner nunca
presente una ejecución parcial como completa.
Forma parte del único borrador consolidado Tondo 0.1. La especificación
principal incorpora las keywords, grammar, semántica general y diagnósticos; este
documento fija el contrato especializado del runner y sus formatos.

En este documento, **debe** expresa un requisito de conformidad, **no puede**
expresa una prohibición, **puede** expresa una capacidad permitida y **se
recomienda** expresa orientación no obligatoria.

## Índice

1. [Propósito y principios](#1-propósito-y-principios)
2. [Integración en Tondo 0.1](#2-integración-en-tondo-01)
3. [Declaraciones `suite` y `test`](#3-declaraciones-suite-y-test)
4. [Semántica estática](#4-semántica-estática)
5. [Source sets y descubrimiento](#5-source-sets-y-descubrimiento)
6. [Construcción del target de test](#6-construcción-del-target-de-test)
7. [Modelo de ejecución](#7-modelo-de-ejecución)
8. [Selección, orden y paralelismo](#8-selección-orden-y-paralelismo)
9. [Resultados, diagnósticos y salida](#9-resultados-diagnósticos-y-salida)
10. [Contrato de `tondo test`](#10-contrato-de-tondo-test)
11. [Frontera con `assert` y `std.testing`](#11-frontera-con-assert-y-stdtesting)
12. [Patrones de uso](#12-patrones-de-uso)
13. [Características deliberadamente ausentes](#13-características-deliberadamente-ausentes)
14. [Diagnósticos nuevos](#14-diagnósticos-nuevos)
15. [Formato machine-readable](#15-formato-machine-readable)
16. [Conformidad](#16-conformidad)
17. [Referencia rápida](#17-referencia-rápida)

---

## 1. Propósito y principios

El sistema de testing de Tondo persigue catorce objetivos:

1. Escribir un test ordinario requiere únicamente un nombre y un bloque.
2. Agrupar tests y compartir un recurso costoso requiere únicamente una `suite`
   léxica; no clases, annotations ni registro runtime.
3. El test utiliza exactamente el lenguaje normal: `assert`, `?`, `match`,
   `defer`, `for`, `spawn`, `wait`, `select`, ownership y préstamos conservan su
   significado.
4. Logs, tags, fallo inmediato y skip explícito funcionan también desde helpers
   y concurrencia estructurada sin obligar a recibir ni propagar un
   `TestContext`.
5. Ownership de código, partición y orden de ejecución son inputs explícitos,
   auditables y reproducibles.
6. Un mismo resultado alimenta salida humana, JSON canónico y JUnit XML sin
   volver a ejecutar tests.
7. Reintentar un fallo es siempre explícito, conserva cada intento y utiliza una
   frontera de aislamiento nueva.
8. El código temporal puede ejecutarse con el API de producción sobre un reloj
   virtual determinista, sin convertir timeouts del runner en tiempo simulado.
9. Repetir una selección para buscar flakiness es distinto de reintentar un
   fallo y cada iteración comienza en un worker nuevo.
10. Artefactos y snapshots pertenecen al intento exacto, tienen formatos
    versionados y nunca se publican o actualizan implícitamente.
11. Discovery, plan, orden y presentación canónica son deterministas y
   observables; todo campo operacional no reproducible se identifica como tal.
12. Un test ve el entorno de quien lo ejecuta y la raíz del proyecto como
    directorio de trabajo; lo que cambie de ambos no llega al test siguiente.
13. El código y las dependencias de test no cambian el artefacto de producción.
14. El núcleo no introduce clases de test, annotations, macros, reflection ni
   hooks de ciclo de vida.

Forma mínima:

~~~tondo
test addReturnsSum {
    assert(add(20, 22) == 42)
}
~~~

Forma jerárquica:

~~~tondo
suite arithmetic {
    let offset = 20

    test addsValues {
        assert(offset + 22 == 42)
    }

    test subtractsValues {
        assert(22 - offset == 2)
    }
}
~~~

`test` existe porque el registro estático de entradas, su aislamiento y su
acceso unitario a declaraciones privadas no pueden expresarse como una función
de librería sin introducir registro en runtime, efectos top-level, reflection,
convenciones mágicas de nombres o boilerplate manual. `suite` existe porque el
lifecycle de un grupo seleccionado, la identidad jerárquica y el teardown
posterior a todos sus descendientes tampoco pueden expresarse mediante un bloque
ordinario sin exponer el runner dentro del programa.

La declaración no sustituye a una librería de assertions. El lenguaje define
el test como unidad ejecutable; `assert` proporciona la comprobación mínima y
`std.testing` fija un núcleo sellado de control, metadata, evidencia, snapshots
y tiempo virtual y añadirá comparaciones, diffs y recursos de test como API
ordinaria.

## 2. Integración en Tondo 0.1

### 2.1 Una sola edición

Tondo todavía no ha publicado su primera versión. Por ello el lenguaje de
testing se integra directamente en Tondo 0.1 y no crea una edición intermedia.
Este documento y la especificación principal evolucionan como un único contrato
vivo: cualquier cambio actualiza referencias, parser, formatter, diagnostics,
tests y conformidad en el mismo bloque.

No se conserva un corpus, snapshot o dialecto anterior a esta integración. Una
implementación solo puede anunciar soporte parcial si declara expresamente los
componentes del contrato actual que todavía no implementa.

### 2.2 `test` y `suite` son keywords en Tondo 0.1

Tondo 0.1 reserva `test` y `suite`. Por tanto:

- Ninguna de las dos puede utilizarse como identificador no calificado.
- Una función, variable, tipo, módulo o parámetro de usuario no puede llamarse
  `test` ni `suite`.
- La API estándar utiliza el nombre de módulo `std.testing`, no `std.test`.
- Los tests negativos pueden demostrar que ambos nombres se rechazan como
  identificadores, pero no existe una ruta de compatibilidad que los acepte.

Reservarlas globalmente evita keywords contextuales cuya interpretación dependa
del source set o del lugar del parser.

`log`, `tags`, `failNow`, `skip`, `attach`, `snapshot`, `withVirtualTime`,
`VirtualTime`, `settle` y `advance` no son keywords ni nombres predeclarados.
Son declaraciones del módulo test-only `std.testing` y se resuelven mediante un
`import` ordinario.

### 2.3 Una sola forma por concepto

No existen formas equivalentes como:

~~~text
@test
#[test]
test fn name()
test name(context)
fn testName(test: Test)
testing.register(...)
describe name { ... }
beforeAll(...)
afterAll(...)
~~~

Las dos formas canónicas son:

~~~text
test identifier block
suite identifier suite-block
~~~

### 2.4 Dependencia del contrato temporal de producción

El tiempo virtual no define una segunda API temporal exclusiva de testing. Su
implementación exige que la especificación estándar haya fijado antes un
sustrato mínimo compartido:

- `Duration` como valor portable con quantum canónico de nanosegundo, signo y
  overflow explícitos.
- `Instant` monotónico, sin relación implícita con calendario o zona horaria.
- Suspensión, timers y deadlines ligados al executor.
- Identidad opaca de proveedor y rechazo de operaciones entre instantes de
  dominios distintos.
- Los puntos de cancelación, overflow, resolución y capabilities de esas
  operaciones.

`withVirtualTime` intercepta exactamente ese sustrato. El programa probado
continúa llamando a las mismas APIs que usaría en producción y no recibe un
`Clock` de test como parámetro. Calendario civil, timezone data y sincronización
con reloj de pared pertenecen a la biblioteca estándar Tondo 0.1, pero no son
requisito del dominio virtual ni se virtualizan implícitamente.

El tiempo virtual se construye sobre ese sustrato de `std.time`, no sobre
nombres, duraciones o bridges privados del runner.

### 2.5 Cleanup que espera

Testing no añade `beforeAll`, `afterAll`, callbacks de teardown ni una operación
privada para esperar cleanup. Tondo 0.1 admite en cualquier función o entrada
la misma forma visible para registrar una llamada infallible, suspenda o no:

~~~tondo
defer Service.stop(service)
~~~

La grammar consolidada de Tondo 0.1 contiene:

~~~ebnf
defer_stmt = "defer", ( postfix_expression | block ) ;
~~~

El `postfix_expression` debe terminar en un `call_suffix`. El cleanup puede
esperar como cualquier llamada; el registro nunca ejecuta ni inicia la
operación.

La llamada no se inicia al registrar el `defer`; sus operandos y ownership se
reservan con las reglas ordinarias y se invoca y espera al abandonar el scope,
en su posición LIFO. La forma:

- Solo acepta una llamada `fn(...): Unit` infallible, que puede esperar como
  cualquier llamada.
- Admite como máximo el mismo único operando afín propietario que un `defer` de
  llamada ordinario.
- La variante de bloque puede esperar, pero no puede usar `spawn`, propagar un
  error ni crear un hook de testing.
- Ejecuta las demás entradas de cleanup aunque produzca pánico y conserva la
  precedencia general de pánicos suprimidos.
- No se cancela por la salida cooperativa que inició el unwind; timeout,
  resource limit, interrupción externa o pérdida de aislamiento continúan
  pudiendo terminarla.

La especificación principal incorpora esta extensión general de `defer`, su
grammar, efectos y ownership. Una suite la reutiliza sin semántica especial:

~~~tondo
suite remoteApi {
    let service = TestService.start()?
    let endpoint: String = service.endpoint()
    defer TestService.stop(service)

    test reportsHealth {
        assert(readHealth(endpoint)?.ready)
    }
}
~~~

Un backend no puede implementarla bloqueando un worker del host ni ocultando el
cleanup que espera. Si el target no puede conducir la llamada durante unwind, debe rechazar
el artefacto por capability antes de ejecutar tests.

## 3. Declaraciones `suite` y `test`

### 3.1 Sintaxis

~~~tondo
test parsesNegativeNumbers {
    assert(parseInt("-12") == ok(-12))
}
~~~

Gramática:

~~~ebnf
top_decl      = const_decl | type_decl | alias_decl | enum_decl
              | trait_decl | impl_decl | derive_decl | function_decl
              | test_decl | suite_decl ;
test_decl      = "test", identifier, block ;
suite_decl     = "suite", identifier, suite_block ;
suite_block    = "{", { NL | statement },
                 { suite_member, { NL } }, "}" ;
suite_member   = test_decl | suite_decl ;
~~~

`test_decl` puede aparecer en nivel superior o como miembro directo de una
`suite`. `suite_decl` puede aparecer en nivel superior o como miembro directo de
otra `suite`. Ninguna puede aparecer dentro de una función, cierre, `impl`,
trait, bloque ordinario, body de `test`, sentencia, `if`, `for` ni script.

El prefijo de un `suite_block` contiene cero o más sentencias ordinarias de
setup. Después del primer `suite_member` solo pueden aparecer otros miembros y
saltos de línea; no existe una expresión final ni un epílogo implícito. La
gramática conserva una suite vacía para recovery y tooling, pero la comprobación
emite `E2004`: cada suite válida contiene al menos un miembro directo. Puesto que
la regla se aplica recursivamente, toda suite válida contiene al menos un `test`
descendiente.

El parser Tondo 0.1 reconoce ambos nodos dentro de una forma módulo y los
conserva aunque la comprobación posterior determine que la fuente es
`production`. Esa separación permite emitir `E2001` con el range completo sin
crear un segundo dialecto del parser.

Ninguna declaración admite:

- `pub` ni `priv`.
- Parámetros.
- Parámetros genéricos ni constraints.
- Receptor.
- Anotación de retorno o de error.
- Modificadores de suspensión explícitos o `unsafe`.
- Atributos.
- Nombre string alternativo.

Una descripción humana opcional se escribe como documentación. El identificador
continúa siendo la identidad estable:

~~~tondo
/// Verifica el redondeo simétrico alrededor de cero.
test roundsHalfAwayFromZero {
    assert(round(1.5) == 2)
    assert(round(-1.5) == -2)
}
~~~

### 3.2 Árbol estático

`suite` es siempre un contenedor y `test` es siempre una hoja. Un test no puede
contener tests ni suites. Todas las sentencias del prefijo de una suite
pertenecen a su setup; un `assert` allí comprueba ese setup y su fallo pertenece
a la suite, no a uno de sus descendientes.

Los miembros directos de un mismo nivel forman un namespace de tooling único.
Dos miembros `suite`/`test` con el mismo identificador son `E2002`, incluso si
proceden de archivos distintos. Las suites no se reabren, fusionan ni extienden
por repetir su nombre.

El árbol completo se construye durante compilación. Nombres calculados, registro
runtime, suites dentro de control de flujo y generación de subtests desde un
`for` están prohibidos. Por tanto, `--list` nunca necesita ejecutar setup para
descubrir un nodo.

### 3.3 Nombre e identidad

Los nombres de suites y tests siguen la convención `camelCase` de las funciones.
Incumplirla produce el warning de naming ordinario. `_` es un descarte, no una
identidad de tooling, y no puede ocupar ninguna de estas posiciones.

La identidad semántica exacta de un nodo incluye:

~~~text
PackageId + source class + module path + ordered node path + node kind
~~~

Las identidades visibles del runner son:

~~~text
package-name::unit::module.path::testName
package-name::unit::module.path::suiteName::testName
package-name::integration::relative.path::testName
package-name::integration::relative.path::suiteName::nestedSuite::testName
~~~

Tooling la interpreta con la forma cerrada:

~~~ebnf
visible_node_id = package_name, "::", source_kind, "::",
                  logical_module_path, "::",
                  identifier, { "::", identifier } ;
source_kind     = "unit" | "integration" ;
~~~

Un módulo se nombra por su path dentro del paquete; el módulo raíz, que no
tiene path propio, usa el nombre del paquete:
`application::unit::application::addsValues`.

El nombre de paquete mostrado es el nombre local declarado por el manifiesto;
la identidad interna conserva el `PackageId` completo para distinguir versiones
u orígenes diferentes. El segmento de clase evita que un unit test y una raíz
de integración produzcan selectores visibles ambiguos. Cada descriptor indica
además si el ID corresponde a una `suite` o un `test`; dos nodos de distinto kind
no pueden compartir el mismo ID.

Suites y tests forman un registro de tooling separado de los namespaces de tipos
y valores. Puede coexistir una función y un nodo con el mismo identificador:

~~~tondo
fn normalize(value: String): String {
    value
}

test normalize {
    assert(normalize("value") == "value")
}
~~~

Un nodo no puede referenciarse, importarse, llamarse ni convertirse a un valor
de función. La única relación entre suite y descendiente es la arista estática
registrada por el toolchain.

### 3.4 Formato canónico

El formatter emite:

~~~text
test name {
    body
}

suite name {
    setup

    test child {
        body
    }
}
~~~

Hay exactamente un espacio después de `test` o `suite` y otro antes de `{`. El
body de test utiliza las reglas ordinarias de bloques. En una suite, el formatter
separa mediante una línea vacía el setup de su primer miembro y dos miembros
consecutivos igual que dos declaraciones de módulo. Nunca transforma una función
en test, un test en suite ni infiere nodos a partir de nombres.

## 4. Semántica estática

### 4.1 Entradas ocultas

Cada test se comprueba como una entrada privada no direccionable equivalente a:

~~~text
fn <test-entry>(): Unit ! E
~~~

El símbolo sintético no puede escribirse ni observarse desde fuente. El body:

- Tiene resultado normal `Unit`.
- Infiere localmente una unión cerrada `E` de errores, como el `main` implícito
  de un script.
- Es infallible cuando no propaga ni produce errores.
- Puede usar `return`, que sale únicamente del test actual.
- Puede usar `fail` y `?`; ambos alimentan el canal inferido `E`.


Una expresión final distinta de `Unit`, un `return` con valor incompatible o
cualquier error de tipos utiliza los diagnósticos ordinarios. No existe un tipo
especial `TestResult`.

El prefijo de setup de cada suite se comprueba como otra entrada privada
equivalente a `fn <suite-setup>(): Unit ! E`, con unión cerrada inferida
`E`. Su entorno local permanece vivo mientras el runner ejecuta los
descendientes seleccionados y abandona después el scope léxico de la suite. Ese
entorno y sus entradas de ejecución no son valores Tondo, no tienen ABI pública
y no pueden observarse desde fuente.

El setup admite `fail` y `?`, que hacen fallar la fase, pero no `return`: una
suite no puede terminar normalmente ocultando descendientes registrados. La
transferencia de control que intente abandonar el setup utiliza `E1205`. Una
suite tampoco produce un `SuiteResult` visible; el runner conserva su lifecycle
en el reporte de tooling.

### 4.2 Esperas y concurrencia

No se escribe `async test` ni `async suite`: un test espera y usa `spawn` como
cualquier función, y `job.wait()` recoge el resultado de una tarea.

~~~tondo
test loadsConfiguration {
    let config = loadConfiguration()?
    assert(config.port > 0)
}
~~~

El setup de suite puede suspender y propagar errores:

~~~tondo
suite remoteApi {
    let service = TestService.start()?
    let endpoint: String = service.endpoint()
    defer TestService.stop(service)

    test reportsHealth {
        assert(readHealth(endpoint)?.ready)
    }
}
~~~

`scope`, `spawn`, `Join`, `Send`, `Share`, préstamos a través de suspensión,
cancelación y cleanup conservan exactamente la semántica general:

~~~tondo
test downloadsBothDocuments {
    let first = spawn download("/first")
    let second = spawn download("/second")

    assert(first.wait()?.length() > 0)
    assert(second.wait()?.length() > 0)
}
~~~

El scope raíz creado por el runner no cuenta como `scope` léxico para `spawn`.
Una suite o test escribe `scope` de forma explícita igual que un script.

### 4.3 Ownership, préstamos y `defer`

Una suite o test no relaja ownership. Todo valor afín, préstamo o cleanup debe
satisfacer las mismas reglas que en una función normal.

`defer` es la única construcción de teardown del lenguaje:

~~~tondo
test writesAndReadsRecord {
    let workspace = createWorkspace()?
    defer Workspace.remove(workspace)

    writeRecord(workspace, "Ada")?
    assert(readRecord(workspace)? == "Ada")
}
~~~

Dentro de una suite, un `defer` registrado por el setup pertenece al scope
léxico de esa suite. Se ejecuta después de que terminen todos sus descendientes
seleccionados, en LIFO y con las reglas ordinarias. Si el setup falla antes de
alcanzar los miembros, se ejecutan los defers que ya hubiera registrado. La
forma general `defer` de 2.5 permite finalizar un recurso esperando sin
introducir un hook de suite; conserva resultado `Unit` infallible, ownership,
orden, pánico y límites de cualquier otro cleanup.

Un descendiente puede leer un binding de setup de sus suites ancestras solo
cuando:

- Fue declarado con `let`.
- Su tipo cumple `Copy + Send + Share`.
- La referencia no mueve, presta con `mut`/`var` ni consume el binding ancestral.

El runner construye un snapshot lógico de esas capturas para cada hijo antes de
programarlo. Un binding `var`, un préstamo `ref`/`mut`/`var` o un valor afín no
puede cruzar esa frontera y produce `E2005`.
Constantes, funciones y declaraciones de módulo se resuelven por nombre y no son
capturas.

Así la suite conserva ownership del recurso costoso y expone a sus tests solo
datos compartibles:

~~~tondo
suite userApi {
    let service = TestService.start()?
    let endpoint: String = service.endpoint()
    defer TestService.stop(service)

    test createsUser {
        let client = ApiClient.connect(endpoint)?
        defer ApiClient.close(client)

        assert(client.createUser("Ada")?.name == "Ada")
    }
}
~~~

Compartir identidad deliberadamente requiere un tipo que satisfaga el mismo
contrato, por ejemplo un `Ref[T]` cuyo tipo completo cumpla `Send + Share`.
`suite` nunca convierte estado mutable ordinario en estado concurrente seguro.

Un pánico, error, `return` o cancelación estructurada de lenguaje de un test
ejecuta su unwind antes de entregar el resultado al runner. Los terminales de
suite siguen el lifecycle definido en la sección 7.

### 4.4 Unsafe

No existe `unsafe test` ni `unsafe suite`. Una operación raw requiere una región
`unsafe` local:

~~~tondo
test readsAlignedByte {
    let address = makeTestAddress()
    let value = unsafe {
        address.read()
    }

    assert(value == 42u8)
}
~~~

La presencia de una suite o test nunca rebaja las obligaciones de procedencia,
alineación, inicialización, aliasing o lifetime.

### 4.5 Visibilidad

Una suite o test unitario ve las declaraciones privadas del módulo al que
acompaña. Esa es una concesión estática de visibilidad, no reflection ni acceso
raw.

Una suite o test de integración pertenece a un consumidor separado y solo ve la
API pública importada. No existe una opción del runner que eleve su visibilidad.

Los campos privados, nombres ocultos y tipos opacos continúan ausentes de
diagnósticos y reportes cuando el test no tiene visibilidad válida.

### 4.6 Ausencia de efectos de importación

Un setup de suite o body de test solo se ejecuta cuando el runner invoca su
entrada. Importar un módulo que contiene un overlay de test no ejecuta nodos ni
registra callbacks en runtime.

El orden textual de suites y tests no produce inicialización global. Tondo
continúa sin globals mutables ni efectos de importación.

## 5. Source sets y descubrimiento

### 5.1 Clases de fuente

El plan cerrado de un build de test asigna a cada fuente exactamente una clase:

~~~text
production
unit-test
integration-test
~~~

La clase, path lógico, edición, target, capacidades y contenido forman parte de
la identidad del build de test. La clase no se deduce dentro del compilador a
partir de un path físico; el frontend recibe el plan ya resuelto.

Solo una fuente `unit-test` o `integration-test` puede contener `test_decl` o
`suite_decl`. Encontrar cualquiera en `production` produce `E2001`.

`std.testing` es un módulo test-only. Solo forma parte del grafo cerrado de un
artefacto de test; importarlo desde una fuente o dependencia activa de
producción produce `E2003`. Esta restricción cubre todo su núcleo sellado y los
helpers portables que se añadan posteriormente: ningún producto publicable
adquiere una dependencia sobre el runner.

### 5.2 Descubrimiento convencional de `tondo test`

Antes de clasificar tests, la CLI materializa el proyecto por convención. La
raíz por defecto es el directorio actual y `--project <dir>` permite elegirla;
no se exige ningún manifiesto JSON. Si existe `src/`, sus `.to` y los `.to` de
`tests/` forman el conjunto de test. Sin `src/`, solo se aceptan un `main.to` o
un `tondo.toml`; los `.to` del nivel raíz y, si existe, el árbol `tests/` forman
el conjunto. Los comandos de producción excluyen en ambos layouts `*_test.to`
y `tests/`; solo esta entrada de discovery los añade. Un archivo de otro
sistema que el del build, también de test (`watch_macos_test.to`), queda
fuera (6.8 del lenguaje): sus tests no se ejecutan en esta máquina, y el
editor los muestra sin ejecutarlos. Se ignoran symlinks,
directorios ocultos, `target/` y `vendor/`. El nombre de paquete, target,
perfil, capabilities y features salen de `tondo.toml` o de defaults cerrados.
External dependencies require `tondo.lock`; without dependencies the lock
is materialized in memory. Its production records describe only the production
graph. `tondo test` validates that graph first and derives the test overlay lock
in memory. An optional `test.packages` section closes test-only source and
interface inputs separately, as specified by the toolchain. A project without
production sources can use a lock containing only that section. None of these
paths edits the lock or introduces a JSON project manifest.

Cuando el manifiesto no declara source sets de test explícitos, el comando
oficial aplica estas convenciones ASCII, case-sensitive:

- Un archivo con sufijo exacto `_test.to` situado dentro de un source root de
  producción es `unit-test`.
- Un archivo `.to` situado bajo el directorio de proyecto `tests/` es
  `integration-test`.
- Dentro de `tests/`, la regla de integración tiene precedencia aunque el
  archivo termine en `_test.to`.
- Ningún otro archivo se descubre implícitamente como test.

El toolchain convierte los paths físicos descubiertos en paths lógicos antes de
compilar, ordena esos paths por bytes UTF-8 y registra el conjunto exacto en el
artefacto de test.

La invocación descubre únicamente tests del paquete raíz seleccionado. No
ejecuta tests incluidos en dependencias normales o de desarrollo. Un workspace
con varios paquetes materializa una invocación cerrada por paquete y conserva
sus reportes separados o los agrega mediante un formato de workspace distinto.

Un manifiesto puede sustituir esas convenciones mediante source sets cerrados,
pero debe clasificar cada entrada como unit o integration. No puede cambiar la
semántica de ambas clases ni inventar una tercera con mayor visibilidad.

La frontera implementada de discovery es pura y host-independent. El host
enumera candidatos y aporta, para cada uno, `physical_path`, `logical_path`,
identidad de módulo y dos comprobaciones de filesystem: que sea un archivo
regular y que la resolución de symlinks no escape de la raíz declarada. El
clasificador no abre paths ni sigue symlinks. Rechaza paths absolutos,
backslashes, componentes vacíos, `.`/`..` y saltos de línea, además de cualquier
entrada no regular, escape por symlink, colisión física o colisión de
`(class, logical_path, module)`.

La clasificación usa la precedencia anterior y solo roots físicos y lógicos
explícitos. La entrada se ordena por bytes UTF-8 del path físico canónico y
recibe el input estable `source:<class>:<physical-path>`. Antes de solicitar
bytes o crear un worker, el conjunto se reconcilia contra el plan cerrado por
la identidad completa `(class, physical_path, logical_path, module, input)`.
Faltantes y adicionales son deriva de plan y terminan la invocación; nunca se
acepta que discovery cambie silenciosamente el build.

### 5.3 Unit test companions

Un archivo unitario acompaña al módulo derivado de sus fuentes hermanas:

~~~text
src/math.to
src/math_test.to
~~~

Ambos contribuyen al module path de producción. La compilación ocurre en dos
fases:

1. El módulo de producción se resuelve y comprueba sin fuentes de test.
2. Sobre esa unidad semántica sellada se aplica el overlay unitario.

El overlay puede leer declaraciones privadas y añadir imports, declaraciones
privadas auxiliares, suites y tests. No puede:

- Hacer que una fuente de producción inválida compile.
- Reabrir ni volver a resolver bodies de producción.
- Cambiar la interfaz pública, capacidades derivadas o artefacto de producción.
- Exportar una declaración `pub`.
- Ser importado desde un source set de producción.

Una colisión entre una declaración auxiliar y una declaración ya visible utiliza
las reglas ordinarias de nombres. Suites y tests permanecen en su registro
separado.

### 5.4 Integration test roots

Cada fuente descubierta bajo `tests/` actúa como raíz de un consumidor de test.
El toolchain le asigna un PackageId sintético de integración distinto al paquete
probado. El paquete probado y las dev-dependencies solo están disponibles bajo
los nombres declarados en el plan; todo import sigue siendo explícito.

La identidad visible conserva el nombre del paquete probado y utiliza el path
lógico relativo a `tests/`, sin extensión. Por ejemplo,
`tests/http/client.to` produce IDs bajo
`application::integration::http.client::...`; el PackageId sintético permanece
en la identidad semántica interna y evita conceder visibilidad privada.

Por ello una raíz de integración:

- No comparte scope de módulo con las fuentes de producción.
- No accede a declaraciones privadas.
- Puede contener funciones, tipos, constantes y helpers privados propios.
- No puede publicar una interfaz ni convertirse en dependencia de producción.

Dos raíces físicas no comparten declaraciones implícitamente. Helpers
compartidos se proporcionan mediante una dependencia de test o source set
explícito, con identidad y hash fijados.

### 5.5 Dev-dependencies y generación

Las dependencias de test forman un subgrafo cerrado de interfaces del lockfile,
identificado por alias, `PackageId`, path de interfaz y hash exactos. Un edge
transitivo solo puede apuntar a otra dev-dependency del mismo grafo o al
PackageId de `std` fijado por el compilador; una referencia a producción y los
ciclos se rechazan antes de materializarlo. Pueden ser usadas por unit e
integration tests, pero no quedan disponibles al compilar el target de
producción: el lookup desde `production` falla de forma explícita y nunca hace
fallback al grafo de test. La identidad del producto se calcula únicamente con
los inputs de producción, por lo que añadir o cambiar una dev-dependency no
modifica su interfaz ni su artefacto publicable.

Una fuente generada puede ser test solo si su salida declarada especifica la
clase correspondiente. Generadores de test conservan las mismas restricciones
de red, reloj, entorno y aleatoriedad declarada que cualquier otro generador.

El build de producción debe producir la misma interfaz y artefacto
independientemente de que existan, cambien o desaparezcan tests y
dev-dependencies.

### 5.6 Invocación o selección vacía

Una invocación normal que descubre cero tests hoja o cuyo selector no selecciona
ninguno falla con un diagnóstico de tooling. No se considera éxito silencioso.
Una declaración `suite` vacía ya fue rechazada estáticamente y no altera este
conteo. `--allow-empty` permite solicitar explícitamente exit status exitoso
cuando discovery o el selector básico puedan no producir tests.

Una selección no vacía puede producir un shard vacío. Ese resultado es válido y
termina con éxito sin exigir `--allow-empty`: el conjunto anterior al shard sí
existía y la partición simplemente no asignó ninguna hoja a ese índice.

### 5.7 Ownership mediante CODEOWNERS

El plan de test puede asociar owners estáticos a cada suite y test a partir de
un archivo CODEOWNERS. `--codeowners auto`, que es el default, busca en este
orden desde la raíz lógica del repositorio y usa únicamente el primer archivo
existente:

~~~text
.github/CODEOWNERS
CODEOWNERS
docs/CODEOWNERS
~~~

La raíz del repositorio es el directorio más cercano, desde el proyecto hacia
arriba, que contiene `.git`; sin él, la raíz del proyecto.

`--codeowners <path>` selecciona un archivo explícito y
`--codeowners none` desactiva la resolución. Un path explícito es lógico,
relativo a la raíz, no contiene `.`/`..`, no escapa mediante symlink y debe
resolver a un archivo regular legible; incumplirlo es error de tooling. En modo
`auto`, un candidato existente pero inválido o ilegible falla y no provoca
fallback al siguiente. La raíz del repositorio y el path elegido se
materializan antes de compilar; su forma física no aparece en identidades ni
reportes.

El archivo debe ser UTF-8 sin BOM. Se divide por `LF`, se elimina un `CR` final
y se separa cada línea por espacios o tabs ASCII. Blank lines y líneas cuyo
primer carácter no blank es `#` se ignoran. Una línea activa contiene
exactamente un pattern no vacío seguido de uno o más owners no vacíos. No
existe comentario inline.

Tondo implementa el subset portable fijado aquí, no extensiones particulares de
un proveedor. Cada pattern se compara de forma case-sensitive por scalars
Unicode contra el path lógico relativo a la raíz, con `/` como único separador:

- Un `/` inicial no forma parte del match y obliga a comenzar en el primer
  segmento.
- Sin ese anclaje, un pattern que no contiene `/` puede coincidir con cualquier
  segmento completo.
- Un pattern sin `/` que coincide con un segmento no final cubre su subárbol;
  si está anclado, solo puede hacerlo desde el primer segmento.
- Cualquier otro pattern se compara con el path completo desde la raíz.
- Un `/` final equivale a añadir `**` y cubre el subárbol.
- `*` consume cero o más scalars salvo `/`; `?` consume exactamente uno salvo
  `/`; `**` consume cero o más scalars y puede cruzar `/`.
- El resto de scalars es literal. Segmentos vacíos interiores, `.` y `..` son
  inválidos.

El subset no admite negación `!`, rangos `[]`, backslash ni escape de un `#`
inicial. La última línea coincidente gana y aporta todos sus owners conservando
el orden textual y duplicados.

Un owner es el token UTF-8 opaco no vacío delimitado anteriormente, normalmente
`@usuario`, `@organización/equipo` o un email. El runner nunca valida la
identidad contra red, membresía, visibilidad ni permisos del proveedor. Un
archivo o línea activa inválidos producen un diagnóstico de tooling: Tondo no
ignora ownership roto de forma silenciosa.

Cada nodo se resuelve contra el archivo lógico que contiene su declaración. Por
ello todos los nodos declarados en un mismo archivo reciben el mismo resultado
CODEOWNERS. Una fuente generada utiliza su origin path declarado; sin un origen
lógico dentro del repositorio obtiene `owners: []`. Ausencia de archivo o de
match también produce el array vacío y no falla por defecto.

El plan registra modo, source path lógico, bytes y SHA-256 del CODEOWNERS
efectivo. Cambiarlo altera el artefacto y reportes de test, pero nunca la
interfaz ni el producto de producción.

La implementación mantiene esta resolución en una frontera pura: el host
entrega los candidatos y sus bytes/atestaciones; el parser no abre archivos,
consulta red ni verifica identidades o permisos de owners. `auto` usa solo las
tres ubicaciones y la precedencia indicadas, `none` no selecciona ninguna y un
path explícito exige un candidato presente y válido. La salida conserva el
path lógico elegido, el SHA-256 lowercase de sus bytes originales y las reglas
ya normalizadas. Los owners se obtienen con `owners_for(path)` para cada
declaración; un origen generado ausente usa `owners_for(null)` y recibe `[]`.
La falta de un match también produce `[]`, mientras que un archivo existente
pero inválido termina la resolución sin fallback silencioso.

## 6. Construcción del target de test

### 6.1 Compilación completa antes de ejecutar

El runner debe resolver, comprobar, bajar y verificar todas las fuentes activas
antes de iniciar la primera entrada de usuario. Si existe cualquier error de
compilación:

- No se ejecuta ningún test.
- Se emiten los diagnostics ordinarios.
- El comando termina como fallo.

Un filtro limita ejecución, no compilación. Tests no seleccionados continúan
typecheckeándose para evitar que código roto quede oculto por una invocación
parcial.

### 6.2 Artefacto de test

El artefacto contiene:

- Identidad del package graph y lockfile.
- Edición, target, perfil y capacidades.
- Source sets y paths lógicos activos.
- Árbol ordenado de suites/tests, parent IDs y source ranges.
- Configuración y resultado estático de ownership por nodo.
- Entradas privadas de setup y de tests hoja.
- Las operaciones de control de testing y la asociación de cada entrada con su
  envelope privado de ejecución.
- Las operaciones de attachment y snapshot, el snapshot store
  `tondo-snapshot-store-0.1/2`, su hash previo y el artifact store efectivo.
- Las operaciones del dominio temporal.

No contiene un registro mutable de funciones ni descubre tests mediante
reflection en runtime.

El artefacto de test no es una biblioteca publicable ni una dependencia válida.
Su ABI de entrada es interna al toolchain y no forma parte de la ABI pública de
Tondo.

### 6.3 Relación con `main`

Un target de test no busca ni ejecuta `main`. Si el módulo probado contiene un
`main` válido, se comprueba como código de producción pero no actúa como entry
point del test. Con `--library`, el código de producción se comprueba como una
librería para C (toolchain 7.7), sin `main`.

Una fuente de test no puede contener sentencias top-level ni un script raíz. Los
helpers son declaraciones y los efectos comienzan dentro del setup de una suite
seleccionada o del body de un test hoja. Un helper puede invocar
`std.testing`, pero la operación solo se observa al alcanzarlo desde una de esas
entradas.

## 7. Modelo de ejecución

### 7.1 Árbol de ejecución y aislamiento

Después de seleccionar tests hoja, el runner construye el bosque mínimo que los
contiene: cada test seleccionado y todas sus suites ancestras. Ningún otro nodo
se ejecuta.

Cada test hoja obtiene:

- Un scope raíz nuevo.
- Estado de runtime, roots, tasks y handles no observable desde otra hoja salvo
  los snapshots de suite permitidos por 4.3.
- Un envelope privado de control, un buffer ordenado de logs y un mapa de tags.
- Registros por intento inicialmente vacíos de artifacts y comprobaciones de
  snapshot.
- Un registro inicialmente vacío de dominios temporales virtuales pertenecientes
  a ese intento.
- Captura separada de stdout y stderr del runtime Tondo.
- Presupuesto de recursos independiente.
- Un resultado independiente.

Cada suite ejecutada obtiene un entorno de lifecycle separado que conserva
sus bindings de setup y su pila de cleanup hasta que terminan los descendientes.
Los hijos solo observan sus snapshots `Copy + Send + Share`; no reciben acceso
general al heap, stack, préstamos ni propietarios de la suite.
Cada participación de suite comienza además con su propio registro vacío de
dominios virtuales; un dominio abierto y cerrado durante setup o teardown nunca
se hereda por los envelopes de sus descendientes.

Las hojas se ejecutan en procesos trabajadores. Un trabajador ejecuta hojas una
tras otra como llamadas ordinarias, entrando en sus suites y saliendo de ellas:

- Un error recuperable se registra y el trabajador continúa.
- Un pánico, `testing.failNow` o `testing.skip` ejecuta el unwind de la entrada y
  el teardown de las suites abiertas, se registra y termina el trabajador. El
  siguiente test comienza en un trabajador nuevo, que vuelve a ejecutar el setup
  de las suites que necesita.
- Un timeout o un crash (una señal del sistema, por ejemplo desde código de C)
  termina el trabajador desde fuera, y la ejecución continúa igual.
- Entre hojas el runner restaura el directorio de trabajo y el entorno.
- Una hoja que termina dejando tareas vivas falla si no había fallado ya: una
  tarea colgada suele ser un error, y haría inestables las hojas siguientes.
  Antes el runner espera a las que pueden ejecutarse, a las que esperan a una
  de ellas y a las que un temporizador despierta en menos de 100 ms, como mucho
  la sexta parte de `--timeout` y nunca más de diez segundos. Si alguna tarea
  del programa, también una del setup de una suite, espera a la red o al
  sistema, que pueden responder en cualquier momento, espera también hasta ese
  máximo; si no, lo dice en cuanto nada más se ejecuta. El mensaje dice, de cada
  tarea, dónde espera o dónde se ejecuta, y dónde se lanzó; la hoja siguiente
  comienza en un trabajador nuevo.

No existen globals mutables Tondo, así que ningún valor Tondo pasa de una hoja a
otra. Lo que una librería de C guarde en sus globales sí persiste entre hojas de
un mismo trabajador. Una unidad de retry y cada iteración de repeat comienzan
siempre en un trabajador nuevo (8.7, 8.8). Los efectos externos —filesystem,
procesos, red, reloj o servicios— no se revierten mágicamente y deben aislarse
mediante nombres, recursos y cleanup explícitos.

### 7.2 Contexto estructurado del runner

Cada entrada ejecutada queda asociada internamente a un envelope conceptual:

~~~text
TestExecution {
    node_id
    log_sink
    tag_sink
    artifact_sink
    snapshot_sink
    stdout_sink
    stderr_sink
    virtual_time_domains
    cancellation
    limits
}
~~~

Esta forma explica el contrato; no declara un record Tondo. El envelope:

- No es un valor, parámetro, binding, tipo ni capability visible desde fuente.
- No puede obtenerse, almacenarse, moverse, compararse, imprimirse ni
  falsificarse.
- Pertenece a la raíz de ejecución que el runner ya conoce al invocar el ID de
  suite o test.
- Acompaña a frames y tasks, no al thread del host. Llamadas, closures y tasks
  creadas mediante concurrencia estructurada heredan el mismo enlace aunque
  migren entre workers.
- Deja de existir únicamente después de completar hijos y cleanup. Ninguna task
  puede registrar eventos una vez finalizado el nodo.

Cada test hoja recibe un envelope distinto. El setup y teardown de una suite
comparten el envelope de esa suite; sus descendientes reciben otros envelopes y
no pueden escribir logs ni tags en el de la suite ancestral. No existe herencia
implícita de tags, artifacts o snapshots entre suite y descendientes.

Las operaciones selladas de `std.testing` emiten un evento, evidencia o terminal
hacia el envelope activo. No consultan una API `currentTest()`: el runner
atribuye el evento al nodo cuya entrada está conduciendo. Por ello funcionan
desde helpers y tasks estructuradas sin un parámetro `TestContext`, pero no
introducen un global mutable ni un thread-local observable.

`withVirtualTime` añade temporalmente un dominio al mismo envelope. Las tasks
creadas dentro de su closure heredan ese dominio por la raíz estructurada, no
por el thread del host. El controlador `VirtualTime` es un préstamo explícito
para dirigir el reloj; no da acceso a identidad, estado, sinks ni políticas del
test.

El compilador solo admite estas operaciones dentro de un artefacto de test.
`std.testing` no exige la capability `console`; sus logs y tags utilizan canales
del runner, no stdout ni stderr. El dominio virtual tampoco concede una
capability de host ausente: sustituye únicamente el proveedor monotónico de las
APIs temporales que ya fueron admitidas para el target.

El setup de una suite, sus miembros y su cleanup son código ordinario: la suite
es una función cuyo setup termina entregando al runner sus miembros como
cierres, y cuyos `defer` forman su teardown. El runner no reemplaza ese código
por callbacks ni por una máquina de lifecycle paralela.

### 7.3 Lifecycle de suite

Una suite participa una vez en cada trabajador que ejecuta hojas suyas (7.1):
con `--jobs 1` y sin pánicos, timeouts ni crashes, una sola vez por invocación;
después de que uno termine un trabajador, el nuevo vuelve a entrar en las suites
de las hojas que quedan. En cada participación, la suite se ejecuta de esta forma:

1. Si no contiene ningún test seleccionado, no se entra en ella.
2. El runner ejecuta su setup exactamente una vez para esa participación.
3. Tras éxito, materializa los snapshots permitidos y ejecuta sus miembros
   seleccionados. Una suite hija repite el mismo protocolo.
4. El fallo de una hoja se registra y no impide ejecutar sus hermanos.
5. Cuando han terminado todos los descendientes seleccionados, el runner
   abandona el scope de la suite y ejecuta y espera su cleanup ordinario,
   incluidos los `defer` de 2.5. Por estructura, suites internas terminan
   antes que sus ancestras.

No existe lifecycle por orden textual entre hojas. Todos los miembros de una
suite deben poder ejecutarse en cualquier orden y un test individual seleccionado
mediante `--exact` ejecuta primero las mismas suites ancestras.

Si el setup termina por error, pánico, resource limit, timeout o infraestructura:

- La suite conserva ese estado y fase `setup`.
- Se ejecuta el unwind de lenguaje que realmente sea observable, incluidos los
  `defer` ya registrados cuando el terminal lo permita.
- Ningún descendiente suyo comienza.
- Cada test hoja seleccionado bajo ella queda `blocked-setup` e identifica la
  suite que lo bloqueó.
- Suites y tests hermanos fuera de ese subárbol continúan cuando el aislamiento
  sigue siendo fiable.

Si `testing.skip(reason)` alcanza el runner como terminal primario del setup:

- El runner completa hijos estructurados y cleanup ya registrado.
- Si ese cleanup termina correctamente, la suite queda `skipped` con fase
  `setup` y conserva la razón una sola vez.
- Ningún descendiente comienza; sus suites y hojas seleccionadas quedan
  `blocked-skip` y señalan mediante `blocked_by` la suite que conserva la razón.
- Suites y tests hermanos fuera del subárbol continúan.

Un pánico, resource limit, timeout o fallo de infraestructura durante ese
cleanup prevalece sobre el skip. La suite conserva el fallo con fase `setup` y
sus descendientes pasan a `blocked-setup`; un skip nunca oculta cleanup
incompleto.

Si un `defer` produce pánico durante el unwind de un setup fallido, se aplica la
prioridad de terminales de Tondo 0.1 y la fase continúa siendo `setup`: la suite
nunca llegó a admitir descendientes. `teardown` designa exclusivamente el
cleanup iniciado después de que un setup correcto y todos sus descendientes
seleccionados hayan terminado.

Un fallo durante ese teardown conserva fase `teardown`. Un `defer` es
infallible en tipos, pero puede producir pánico, agotar recursos, exceder el
timeout real o perder aislamiento igual que el resto de cleanup. Los resultados
ya producidos por los descendientes no cambian ni se reetiquetan; la suite añade
su propio fallo y hace fallar la invocación. El estado `passed` de una suite
significa únicamente que su setup y teardown terminaron correctamente, no que
todos sus descendientes pasaron.

Este lifecycle equivale a setup/teardown una vez por contenedor y participación,
no una vez global por invocación. No implica `beforeEach` ni `afterEach`: cada
hoja construye sus fixtures propias mediante helpers y `defer`.

### 7.4 Inicio y terminación de entradas

El runner conduce cada body de test y setup de suite y cada teardown hasta uno de estos terminales:

- Retorno normal.
- Error recuperable no manejado.
- Pánico.
- Skip solicitado desde body de test o setup de suite.
- Límite de recursos.
- Timeout del runner.
- Fallo de infraestructura.

Antes de registrar un terminal de lenguaje, el runtime ejecuta cleanup y cancela
y espera hijos estructurados según la especificación base. Una entrada no se
marca como finalizada mientras quede cleanup estructurado pendiente. El tiempo
durante el que una suite solo espera a sus descendientes no ejecuta código de
usuario y no constituye una cuarta fase.

Un skip de test solo se confirma después de completar ese protocolo. Si un
pánico o terminal forzado impide el cleanup, prevalece el fallo.

Si `testing.skip` se ejecuta en una task hija, el envelope marca la entrada
completa como pendiente de skip, solicita cancelación a sus hermanas y lo
propaga a la propietaria en su siguiente punto de cancelación o al abandonar el
`scope`, igual que un pánico de hijo según 11.14 de la especificación base. No se
limita a terminar silenciosamente el hijo. Antes de confirmar el resultado se
espera el cleanup estructurado de todos ellos.

Si varias tasks hijas solicitan skip antes de completar ese teardown, la creada
primero por orden de evaluación aporta la razón. Un skip ya producido por la
propietaria conserva prioridad sobre skips derivados de sus hijos. Cualquier
pánico del propietario o de un hijo prevalece sobre todos los skips.

`testing.skip` no puede utilizarse para abandonar cleanup. Si se invoca durante
un `defer`, unwind o teardown de suite, produce `P2001` y el nodo falla como
`failed-panic`; un pánico primario anterior conserva la precedencia ordinaria.
`testing.log`, `testing.tags`, `testing.attach`, `testing.snapshot` y
`testing.failNow` sí conservan su significado durante cleanup mientras el
envelope siga activo. Las operaciones de evidencia conservan sus límites,
unicidad y diagnósticos; cualquier pánico nuevo sigue la precedencia ordinaria
de cleanup.

### 7.5 Pánico y continuidad

Un pánico termina el test actual después del unwind, no el proceso completo del
runner. El runner conserva el código `P`, ubicación y stack trace disponibles y
continúa con tests posteriores cuando el aislamiento sigue siendo válido.

Un pánico en setup o teardown pertenece a la suite y sigue 7.3. Un crash del
proceso fuera del modelo de pánico, como una señal desde código de C, termina el
trabajador: la entrada en curso queda `crashed`, con la señal o el estado de
salida, y el resto continúa en un trabajador nuevo. Solo la pérdida de fiabilidad
del propio runner es `infrastructure`; entonces termina con exit `3` y no emite
un reporte canónico incompleto, porque todo reporte `tondo-test-report-0.1/1`
válido clasifica cada hoja seleccionada.

### 7.6 Errores recuperables

Un valor que alcanza el canal `E` inferido hace fallar el test o fase de suite
actual. El reporte conserva como mínimo la identidad nominal visible de su tipo
y la ubicación del terminal. Su presentación humana sigue las reglas de la
frontera de `main`: no usa reflection para revelar campos privados ni promete
serialización estable del payload.

Para verificar un error esperado, el test lo consume localmente con `match`; no
deja que alcance al runner.

### 7.7 Inputs de host

El runner no proporciona parámetros mágicos a suites ni tests. Los argumentos
de proceso del programa Tondo son vacíos y su entrada estándar está vacía.

Entorno, cwd, filesystem, red, reloj, entropía y procesos solo existen mediante
sus APIs y capabilities normales:

- El directorio de trabajo inicial es la raíz del proyecto.
- El entorno es el del proceso que ejecuta `tondo test`.
- Entre hojas de un mismo trabajador, el runner restaura ambos (7.1).
- No se concede una capability ausente en el target de producción únicamente
  por tratarse de un test.

Filesystem, red, procesos, entorno y servicios externos pueden hacer que el
resultado dependa de estado que el runner no controla; el reporte no afirma más
reproducibilidad que la del árbol, la selección y el orden.

Dentro de 7.9, las APIs monotónicas admitidas conservan sus firmas y capability,
pero resuelven el proveedor virtual del dominio. Ese proveedor y su cero no son
inputs de host ni permiten acceder a una API temporal que el target rechazaba.

### 7.8 Límites y timeouts

Cada test hoja y cada fase activa de setup o teardown se ejecuta con un timeout
y con presupuestos finitos de output. Los bytes de keys/values de
`testing.tags`, logs, stdout y stderr consumen el presupuesto de output del
mismo nodo; attachments y valores actuales de snapshot consumen presupuestos
separados pero igualmente finitos. El toolchain publica sus defaults. Una
operación que no cabe produce `resource-limit` sin descriptor, object parcial ni
cambio stageado.

`--timeout <segundos>` fija el límite de cada entrada; el default es `60`. Aplica
de forma independiente a un body de test, a un setup de suite y a un teardown de
suite. El reloj de una suite se pausa mientras solo espera descendientes; por
tanto, una suite grande no consume el timeout por sumar la duración de sus tests.
No existe un timeout desactivado.

Un timeout wall-clock es un límite del runner, no un error Tondo ni un pánico. Se
mide con un reloj monotónico real exterior al trabajador y nunca se sustituye ni
avanza mediante `withVirtualTime`. El trabajador se ejecuta en su propio grupo de
procesos; al vencer el timeout el runner termina el grupo completo, con los
procesos que la entrada haya iniciado, y declara la entrada `timeout`. Un timeout
o resource limit nunca se convierte automáticamente en test ignorado.

Timeout, crash y agotamiento de presupuesto pueden impedir que el código Tondo
complete sus `defer`; no son terminales del lenguaje con garantía de unwind. Una
suite o test con efectos externos no puede confiar en teardown de usuario
después de una terminación forzada.

El grace period de una interrupción externa no sustituye `--timeout`: limita
cuánto espera el runner para cancelar y limpiar entradas activas después de que
la invocación completa ya haya sido abandonada.

### 7.9 Dominio de tiempo virtual determinista

`testing.withVirtualTime` ejecuta una closure exactamente una vez dentro
de un dominio temporal nuevo. El dominio pertenece al intento y a la fase que
alcanzó la llamada; no sustituye el reloj de otras hojas, otras fases, suites
descendientes ni código ejecutado antes o después de la closure.

Forma canónica:

~~~tondo
import std.testing
import std.time

test requestTimesOut {
    testing.withVirtualTime((clock) {
        let timeout: time.Duration = requestTimeout()
        let result = spawn requestWithTimeout(timeout)

        clock.advance(timeout)

        assert(result.wait() == RequestOutcome.TimedOut)
    })?
}
~~~

Las tareas creadas dentro de la closure se esperan a más tardar al terminar
su bloque, salvo las que se sueltan (11.11 de la especificación del lenguaje).
Una tarea suelta que sigue viva al cerrar el dominio pasa al reloj del host.
Conserva el tiempo restante de sus propias esperas y de los plazos que abrió
con `within`. Desde el cierre se descuenta el tiempo del host, incluso si
empieza otro dominio. Esto no le da el plazo de la tarea que la lanzó.
El cierre recibe un `VirtualTime`, que puede copiarse pero solo
mueve el reloj mientras su closure se ejecuta; fuera de ella no hace nada. La
closure devuelve `Unit`, puede ser fallible y propaga su unión de
error al body o fase exterior sin envolverla. Pánico, skip, cancelación y cleanup
conservan sus reglas ordinarias y siempre desmontan el dominio antes de terminar
el intento. La llamada a `withVirtualTime` debe iniciarse directamente en la
expresión ordinaria; su espera implícita no puede sustituirse por `spawn`,
porque el cambio de proveedor de reloj es una frontera léxica del intento y no
una tarea concurrente. Las tareas que se quieran controlar se crean dentro de la
closure.

Dentro del dominio:

- El instante monotónico inicial es un cero virtual opaco. Solo sus diferencias
  son observables mediante la API temporal de producción.
- Un `Duration` puede cruzar dominios; un `Instant`, timer o deadline no debe
  mezclarse con otro dominio. La implementación actual no rechaza esa mezcla:
  restar un instante de otro reloj da una duración sin sentido.
  Un `within` abierto fuera del dominio cuya closure entra en él conserva, como
  límite en el reloj virtual, el tiempo que le quedaba al empezar el dominio:
  dentro solo cuenta el tiempo virtual, y al cerrarse el dominio vuelve a contar
  el del host.
- Suspensión, timers y deadlines monotónicos admitidos por el target consultan
  el proveedor virtual. No se reescribe el código ni se inyecta un `Clock`.
- El calendario civil y las APIs que consulten explícitamente reloj de pared no
  se virtualizan en esta edición.
- La cola ready es determinista: tareas listas se ordenan por su secuencia de
  creación y un nuevo wake se añade después de las ya listas. Timers con el
  mismo deadline se despiertan por secuencia de creación.
- Una task terminada deja de participar. Una task está **durablemente
  bloqueada** cuando espera un timer virtual, la terminación de otra task, un
  canal, un lock u otra operación de sincronización del lenguaje. Una espera así
  cuenta como duradera aunque el canal o el lock se compartan con tareas de fuera
  del dominio: el reloj puede avanzar mientras una de ellas está a punto de
  despertarla, así que un test controla lo que espera dentro del dominio.
- La espera de lectura o escritura en una `io.pipe` es duradera mientras
  ambos extremos estén solo en manos de tareas del programa. Si un proceso,
  la red u otro agente externo recibe un extremo, deja de serlo hasta que se
  devuelva el último extremo cedido. Esto se aplica también a las esperas
  que ya habían empezado.
- Esperas sobre filesystem, red, procesos, reloj de pared, syscalls, callbacks
  o recursos que puedan recibir eventos externos nunca son duraderas. No se
  aceleran ni se simulan; doubles y transportes in-memory controlados son la
  forma portable de probar esos casos.

Cuando la task raíz de la closure está esperando en `settle` o suspendida de
forma durable y todas las demás tasks vivas están terminadas o duraderamente
bloqueadas, el scheduler aplica exactamente una de estas acciones:

1. Si hay llamadas a `settle`, las completa todas sin mover el reloj.
2. En otro caso, avanza al primero de los deadlines de los timers y los
   objetivos de las llamadas a `advance`. Despierta los timers de ese instante
   en su orden normativo. Cuando las tareas vuelven a quedar en reposo en ese
   instante, completa las llamadas que hayan alcanzado su objetivo.
3. Si no existe un evento interno capaz de progresar, produce `P2003`
   `test-virtual-time-deadlock`.

Varias tareas pueden llamar a `settle` y `advance` a la vez. Cada llamada
conserva su propia espera y, en su caso, su objetivo. Cancelar una de ellas
retira solo esa espera. Al cerrar el dominio terminan todas las llamadas
pendientes sin avanzar más el reloj, aunque no hayan alcanzado su objetivo.

Por ello un `wait()` ordinario puede atravesar horas de backoff virtual sin
consumirlas en tiempo real. El reloj nunca avanza automáticamente mientras haya
una task runnable o una espera externa no durable.

`clock.settle()` espera implícitamente al caller y conduce las demás tasks hasta que
cada una termina o queda duraderamente bloqueada en el instante actual. Retorna
antes de cualquier salto automático a un timer futuro. Esto permite comprobar
un estado intermedio o la ausencia de un efecto sin elegir una espera
wall-clock.

`clock.advance(duration)` espera implícitamente, exige una duración no negativa y fija un target
exacto `now + duration`. Visita en orden cada deadline no posterior al target,
ejecuta las tasks despertadas
hasta quiescencia en ese instante y finalmente retorna con `now == target`;
durante esa llamada no salta más allá del target. Una duración cero drena el
trabajo debido en el instante actual. Una duración negativa o un overflow del
rango virtual produce `P2005` `test-virtual-time-range` sin wraparound ni
retroceso.

Un envelope puede tener como máximo un dominio activo. Anidar
`withVirtualTime` o abrirlo simultáneamente desde dos tasks hermanas del mismo
intento produce `P2004` `overlapping-test-virtual-time` antes de ejecutar la
segunda closure. Tests distintos pueden mantener dominios paralelos y un mismo
intento puede crear varios dominios secuenciales; cada uno vuelve a su cero
virtual y obtiene un índice creciente.

La garantía de determinismo cubre únicamente eventos gobernados por el dominio.
Si el código realiza I/O externo, su terminación y orden continúan siendo
observaciones del host. Una espera externa puede completar normalmente, pero
impide declarar quiescencia mientras siga pendiente y queda protegida solo por
el timeout wall-clock y los límites reales del runner.

El timeout de 7.8, la duración JUnit y los límites de output siempre utilizan
recursos reales. Un loop runnable, un timer periódico
sin condición terminal o una espera externa atascada no puede esconderse detrás
del reloj virtual.

### 7.10 Interrupción externa de la invocación

Una cancelación solicitada por el usuario, el host o el supervisor de CI no es
un timeout de test, pánico ni fallo de assertion. `SIGINT` y `SIGTERM` son
solicitudes. En la primera el runner:

1. Deja de despachar nuevas entradas e iteraciones.
2. Solicita cancelación cooperativa a cada entrada activa.
3. Conduce hijos y cleanup, incluidos `defer`, hasta completar o agotar el
   grace period real del resource profile.
4. Revoca procesos y recursos de host rastreables y termina cualquier worker que
   no haya cooperado.

Una segunda solicitud puede forzar terminación inmediata. Un worker que no puede
detenerse dentro del grace period convierte la causa en pérdida de fiabilidad y
usa exit `3`; en otro caso la invocación termina con exit `4` `interrupted`.
Un error, pánico, skip o límite observado mientras se cancela forma parte de la
evidencia parcial y no sustituye `interrupted`; únicamente una pérdida de
aislamiento eleva la salida a `3`.

Como quedaron hojas seleccionadas sin una oportunidad de ejecución, la
invocación interrumpida no produce `tondo-test-report`, JUnit ni manifest de
artifacts y no actualiza snapshots. Los outputs finales solicitados conservan
sus bytes anteriores o permanecen ausentes. Blobs de artifacts ya escritos de
forma content-addressed pueden quedar huérfanos, pero nunca se referencian desde
un reporte válido y una limpieza posterior puede eliminarlos.

La salida humana puede mostrar entradas ya observadas como información parcial,
marcada inequívocamente `interrupted`; no es un resultado machine-readable ni
puede reutilizarse como oracle, cache o evidencia de conformidad. Una edición
posterior podría versionar un formato parcial, pero no puede reutilizar el
schema completo ocultando nodos no ejecutados.

## 8. Selección, orden y paralelismo

### 8.1 Orden canónico

El registro, los descriptores y los resultados de suites y tests se ordenan
lexicográficamente por identidad visible completa usando bytes UTF-8. Los
descendientes de una suite forman así un rango contiguo.

La ejecución por defecto utiliza `--jobs 1 --order canonical` y recorre el árbol
en ese orden, entrando en una suite antes de su primer descendiente seleccionado
y abandonándola después del último. Esto proporciona feedback reproducible sin
depender del número de CPUs de la máquina.

### 8.2 Selección

El runner ofrece exactamente tres selectores:

- `--filter text`: substring bytewise, case-sensitive, sobre la identidad
  visible completa de cada test hoja.
- `--glob pattern`: glob portable con match completo sobre la identidad visible
  de cada test o suite.
- `--exact id`: igualdad bytewise con la identidad visible de un test o suite.
- `--bisect <commit>`, con `--exact` o `--filter`: busca el primer commit tras ese en el
  que el test falla, sin tocar el árbol de trabajo: en un worktree propio, con los
  archivos de tests de aquí, para que un test escrito hoy diga si un commit antiguo
  falla. Un commit que no compila no cuenta, y se prueba el siguiente. Con `--bench`
  y `--max-regression`, busca el primero en que un benchmark de la selección
  empeoró respecto a lo que midió el commit bueno, que se mide primero, juzgado como
  en 10.4: con `--regression-by instructions`, por instrucciones, que no cambian con
  dónde cae el código, y un bisect por tiempo puede tomar el azar por un cambio.
  `--bisect-with <orden>` mide cada commit con el `tondo` que la orden de `sh`
  construye en él y nombra en su última línea, relativo al worktree, como
  `cargo build -q --release -p tondo && echo target/release/tondo` en el
  repositorio de Tondo: así se busca el cambio del compilador que hizo más lento un
  benchmark; un commit en que la orden falla no cuenta.
- `--affected <rev>`: los tests que alcanzan lo que cambió desde ese commit, según Git:
  los que nombran, directa o indirectamente, una declaración tocada, o están en las
  líneas cambiadas. Un cambio fuera de toda declaración cuenta para todo su archivo, y
  uno en `tondo.toml` para todos. Sigue los nombres del programa, así que lo que un valor
  llama a través de un trait o un closure se alcanza por lo que lo nombra.

Son mutuamente excluyentes. `--filter` y `--glob` aparecen como máximo una
vez; `--exact` puede repetirse y selecciona la unión de lo que nombra, en una
sola ejecución, y cada id debe nombrar un test o suite: uno que no existe es
una selección vacía (9.6). No existe un selector regex en esta edición.

El glob trata `::` como separador de componentes y admite únicamente:

- `*`: cero o más Unicode scalars dentro de un componente, nunca `:`.
- `?`: exactamente un Unicode scalar dentro de un componente, nunca `:`.
- `**`: cero o más componentes completos, solo cuando constituye por sí mismo
  un componente.

Los demás scalars son literales. El match es case-sensitive, independiente de
locale, sin normalización Unicode automática y sobre el ID completo; nunca es
un match de prefijo implícito. El runner no realiza expansión de shell,
filesystem ni environment. No existen character classes, braces, escapes,
alternativas ni operadores regex.

Un pattern glob es inválido si está vacío, contiene un componente vacío, un `:`
aislado, `**` dentro de otro componente, dos componentes `**` adyacentes o dos
`*` consecutivos dentro de un componente. Esta última regla reserva `**` para
su única forma estructural y mantiene una representación canónica. El matching
debe ser determinista y acotado; una implementación conforme puede utilizar
programación dinámica con complejidad
`O(pattern_scalars * id_scalars)` y no puede introducir backtracking
exponencial.

Un exact o glob match de test selecciona esa hoja. Un exact o glob match de
suite selecciona todos sus tests descendientes. Un mismo pattern puede hacer
match con una suite y con hojas ya incluidas por ella; la unión se deduplica por
ID antes del shard. Puesto que el ID de suite es prefijo de sus descendientes,
un filtro que contiene su path los selecciona naturalmente, pero `--filter`
nunca devuelve una suite sin hojas.

Toda selección incorpora las suites ancestras necesarias. `--list` compila y
valida el árbol, aplica el selector y emite los tests seleccionados junto con
esas suites sin ejecutar ningún setup ni body.

Un selector sintácticamente válido sin matches sigue la regla de selección
vacía de 5.6. Un glob inválido termina con exit `2` antes de materializar inputs
o compilar. Como un shell puede interpretar `*` y `?` antes de invocar al
programa, la forma portable en una shell es citar el argumento, por ejemplo
`--glob 'application::integration::**::creates*'`.

`testing.tags` se ejecuta dentro de una entrada y, por tanto, no participa en
discovery ni selección. No existe `--tag` en esta edición. Añadir filtrado por
tags requerirá metadata declarativa disponible antes de ejecutar código; el
runner nunca ejecuta setup o bodies para decidir qué debe ejecutar.

### 8.3 Sharding estable

`--shard index/count` particiona las hojas obtenidas por 8.2, con índices
humanos desde `1` y `1 <= index <= count`. Ambos componentes son enteros
decimales positivos sin signo ni padding y la opción aparece como máximo una
vez.

Cada ID visible se asigna exactamente a:

~~~text
1 + uint256_be(
    SHA-256("tondo-test-shard-v1\0" || UTF8(test_id))
) mod count
~~~

El string de dominio contiene los bytes ASCII mostrados y un byte `00`; el
digest completo se interpreta como entero big-endian sin signo. El algoritmo
estable se identifica como `sha256-mod-v1`.

Vector normativo: para
`application::unit::math::arithmetic::addReturnsSum`, el digest es
`ee5252232b68a78e79fc22b6e8d761a22e2989369358efc402802d22989f2517`;
con `count = 8` la hoja pertenece al shard `8/8`.

La partición ocurre después de `--filter`/`--glob`/`--exact` y antes del orden
de ejecución. Para una selección e igual `count`:

- Cada hoja pertenece a un único shard.
- Dos shards distintos son disjuntos.
- La unión de `1/count` a `count/count` reconstruye exactamente la selección.
- Cambiar el orden de archivos, `--jobs` o la seed no cambia la asignación.

El runner compila el target completo en cada shard. Cada invocación construye el
bosque mínimo de su propia partición; una suite con hojas en varios shards
ejecuta setup y teardown independientemente en cada proceso. No existe fixture,
envelope ni estado compartido entre shards.

`--list` aplica el shard y permite inspeccionar su plan sin ejecutar código. Una
selección previa vacía conserva la regla de 5.6; un shard vacío derivado de una
selección previa no vacía es un resultado válido.

### 8.4 Orden de ejecución y randomización reproducible

`--order canonical|random` elige la prioridad de dispatch y aparece como máximo
una vez. `canonical` es el default. `--seed hex` solo es válido con
`--order random` o `--schedules` (8.10), y con los dos los siembra a ambos; acepta de uno a dieciséis dígitos ASCII hexadecimales y se
normaliza en reportes como dieciséis dígitos lowercase. No admite prefijo
`0x`, signo, separadores ni whitespace.

Si `random` no recibe seed, el runner obtiene un `U64` de la entropía del host
durante la materialización del plan y antes de compilar, y lo registra. La salida
humana lo muestra siempre; la salida JSON y JUnit lo conserva en sus campos
normativos. No existe una seed ambiental ni oculta. Esa seed generada se
convierte en un input efectivo de la invocación: para reproducirla debe
reutilizarse explícitamente el valor mostrado.

El modo random ordena los miembros directos seleccionados —tests y suites— de
cada padre por el digest:

~~~text
SHA-256(
    "tondo-test-order-v1\0" ||
    seed_u64_be ||
    00 ||
    UTF8(parent_id) ||
    00 ||
    UTF8(child_id)
)
~~~

La raíz utiliza `parent_id` vacío. Los digests se comparan completos en orden
bytewise ascendente y los empates se resuelven por ID bytewise. El algoritmo se
identifica como `sha256-tree-v1`; no depende del PRNG, hash map ni scheduler del
host.

Con seed normalizada `0000000000005eed` y parent
`application::unit::math::arithmetic`, los hijos:

~~~text
application::unit::math::arithmetic::subtractReturnsDifference
  -> 00c637b1e275874ed716704cd93b6b8928b23d378fd457c41a38060684094a68
application::unit::math::arithmetic::addReturnsSum
  -> 9bd8be59d09c20c60e7549466be069ce52f98d8cff6d608878d194029e9650cf
~~~

aparecen en ese orden.

Una suite permanece estructuralmente atómica en la representación del plan:
ejecuta setup, recorre su subárbol ordenado y ejecuta teardown. Los descendientes
permanecen contiguos en el plan; esto no añade exclusión mutua entre entradas
que `--jobs N` permite ejecutar concurrentemente. El modo canonical usa
`id-byte-order-v1`. Ambos modos publican `execution_plan`, un array de IDs hoja
en prioridad de dispatch; los arrays de descriptores y resultados continúan
ordenados por ID.

Con `--jobs 1`, repetir selección, shard y seed reproduce exactamente el orden
observable. Con `--jobs N`, la seed reproduce la prioridad de dispatch, no el
interleaving wall-clock de entradas concurrentes.

### 8.5 Paralelismo explícito

`--jobs N`, con `N > 0`, permite ejecutar simultáneamente hasta `N` entradas de
usuario entre setup, test y teardown. Una suite termina su setup antes de
programar hijos y no comienza teardown hasta que todos sus descendientes
seleccionados han terminado.

El resultado final, los logs y la salida capturada continúan presentándose por
nodo en orden canónico, no en orden de finalización. Eventos de dos envelopes
distintos nunca se intercalan dentro del buffer del otro.

`--workers N`, con `1 <= N <= 1024`, corre el ejecutable de los tests con
`TONDO_WORKERS=N` (toolchain 7.17): sus tareas corren en N workers en vez de uno
por procesador, y con 1 nunca dos a la vez, que es como se reproduce en una
máquina de muchos núcleos una carrera que solo sale con pocos. No tiene que ver
con `--jobs`, que dice cuántos tests corren a la vez.

El runner no garantiza un orden de efectos externos entre tests paralelos. Una
suite que comparta un servicio bajo `--jobs N` es responsable de que ese servicio
admita concurrencia o de solicitar `--jobs 1`. Los snapshots estáticos impiden
data races de lenguaje; el aislamiento de runtime y el máximo global permanecen
obligatorios.

### 8.6 Sin dependencias entre tests

No existe sintaxis para ordenar tests, declarar dependencias ni compartir una
fixture mutable ordinaria entre ellos. Una suite puede compartir snapshots
inmutables y efectos externos explícitos, pero ningún hijo puede preparar estado
para otro.

Cada test debe poder ejecutarse solo mediante `--exact`; el runner entra en las
mismas suites ancestras y debe producir el mismo resultado de lenguaje que
dentro del árbol completo con los mismos inputs declarados. Sharding y
randomización existen para descubrir dependencias accidentales, no para
legitimarlas.

### 8.7 Retries explícitos, acotados y aislados

Sin `--retry` ni `--repeat`, cada nodo participa únicamente en la ronda inicial
de la única iteración. La opción
`--retry N`, con `N >= 0`, autoriza como máximo `N` rondas adicionales. El
default es `0`; el runner nunca infiere retries desde historial, tags, nombre,
owners o estado de CI.

Solo son elegibles los estados `failed-error`, `failed-panic`, `timeout` y
`crashed`.
`resource-limit` e `infrastructure` no se reintentan porque indican que el mismo
perfil no puede garantizar una nueva ejecución fiable. Tampoco se reintentan
fallos de compilación, `skipped`, `blocked-skip` ni un bloqueo como causa
independiente. Un nodo bloqueado por una suite fallida puede volver a ejecutarse
como parte de la unidad que reintenta esa causa.

El estado agregado conserva fallos previos según 9.1, pero la planificación no
puede usarlo para reintentar indirectamente un terminal excluido. Si la
participación más reciente de un candidato terminó en `skipped`,
`blocked-skip`, `resource-limit` o `infrastructure`, no genera otra unidad. Si
terminó `blocked-setup`, la suite causal genera la unidad cuando su fallo es
elegible; si esa suite ya quedó agregada como `flaky-pass`, el nodo todavía
fallido puede generar su propia unidad; y si la causa conserva un terminal
excluido, no se reintenta el subárbol. Así un skip o fallo de infraestructura
nunca se convierte accidentalmente en retry.

La ronda `0` ejecuta el plan original completo. Una ronda posterior solo
comienza después de que todas las entradas y cleanup de la ronda anterior hayan
terminado. Al cerrarla, el runner calcula el estado agregado de cada nodo según
9.1 y construye las unidades de la ronda siguiente:

- Un test hoja con fallo elegible forma una unidad equivalente a
  `--exact <test-id>`: vuelve a ejecutar la hoja y todo el lifecycle de sus
  suites ancestras.
- Una suite cuyo propio setup o teardown conserva un fallo elegible forma una
  unidad de suite: vuelve a ejecutar sus suites ancestras y el subárbol de hojas
  que pertenecía a la selección original de ese shard.
- Una suite exterior elegible absorbe cualquier unidad elegible de suite o test
  contenida en su subárbol. Fuera de ese caso, dos hojas fallidas son unidades
  independientes aunque compartan ancestros; así cada confirmación conserva su
  propia frontera limpia.

Las unidades se ordenan por la primera hoja que contienen dentro del
`execution_plan` original y el ID resuelve cualquier empate. Conservan target,
artefacto compilado, inputs declarados, capabilities, shard, seed, orden,
timeouts y resource profile de la invocación original. Un retry nunca mueve una
hoja a otro shard. Cada ronda vuelve a calcular candidatos desde el estado
agregado y la participación más reciente disponibles al terminarla, aplicando
las exclusiones anteriores. Se detiene cuando no queda una unidad elegible o se
han consumido las `N` rondas.

Cada unidad de retry se ejecuta en un trabajador nuevo. Solo puede
reutilizarse el artefacto compilado inmutable. El trabajador comienza con heap,
executor, tasks, handles, envelopes, tags, logs, stdout, stderr,
registros de artifacts/snapshots, presupuestos y recursos temporales nuevos; no
restaura snapshots de entorno de suite ni reutiliza objetos de un intento
anterior. El snapshot store esperado es el mismo input inmutable de la
invocación; no es estado runtime heredado. Antes de completar el intento, el
runner revoca y espera los procesos y recursos de host que Tondo le haya
entregado de forma rastreable. Un worker que no puede cerrarse limpiamente
produce `infrastructure`, no otra oportunidad silenciosa.

El registro de dominios temporales también comienza vacío. Cada
`withVirtualTime` del nuevo intento vuelve al mismo cero virtual y no hereda
timers, secuencias de task, contadores ni tiempo avanzado. Por tanto un retry
puede confirmar el mismo comportamiento determinista, pero no hacer pasar una
prueba porque su reloj continuó desde el intento anterior.

El límite `--jobs N` es global a la invocación: cuenta conjuntamente las
entradas activas de la ronda inicial y de todos los workers de retry. Lanzar
workers nuevos no permite superar ese máximo. Esta edición no introduce
delay, backoff ni jitter entre rondas.

La frontera nueva evita fugas del runtime Tondo, pero no puede deshacer efectos
externos no controlados en bases de datos, filesystem, red o servicios. Una
fixture de integración que habilite retries sigue siendo responsable de usar
nombres aislados, operaciones idempotentes y cleanup verificable.

Todos los intentos permanecen en los reportes. Un éxito posterior se agrega
como `flaky-pass`, nunca como `passed`. Por defecto `flaky-pass` conserva exit
`1`; `--allow-flaky` permite exit `0` sin cambiar el estado ni borrar el
historial. No existen annotations de retry por test, labels estáticos de flaky
ni una base histórica oculta en este contrato.

Todos los intentos de retry usan `iteration: 1`; `round` distingue la inicial de
las rondas adicionales. `--repeat` es incompatible y nunca reutiliza `round`
para esconder sus iteraciones.

### 8.8 Repetición proactiva y aislada

`--repeat N`, con `N >= 1`, ejecuta la selección completa exactamente `N`
veces para buscar dependencia temporal o de estado antes de observar un fallo.
El default es `1`; un count efectivo `1` no activa una campaña y tiene la misma
semántica de ejecución y policy que omitir la opción. Repeat y retry resuelven
problemas distintos:

- `repeat` vuelve a ejecutar todas las hojas seleccionadas.
- `retry` vuelve a ejecutar únicamente unidades cuyo resultado ya fue elegible.

Por ello `--repeat` es mutuamente excluyente con `--retry` y
`--allow-flaky`. También es incompatible con `--list` y
`--update-snapshots`.

Cada iteración:

1. Conserva target, artefacto compilado, inputs declarados, capabilities,
   selección, shard, seed, orden, timeout y resource profile.
2. Comienza en un trabajador nuevo con heap, executor, tasks,
   handles, suites, envelopes, buffers, dominio temporal y recursos temporales
   nuevos.
3. Ejecuta el mismo `execution_plan`; una seed random reproduce el mismo orden
   en todas las iteraciones y no se deriva silenciosamente otra.
4. Termina y revoca sus recursos antes de comenzar la siguiente.

Las iteraciones son secuenciales. `--jobs N` conserva su significado dentro de
cada una y nunca permite solapar dos iteraciones. Esto evita que repetir cambie
la presión global o convierta el propio modo de detección en una nueva fuente de
interleaving.

Cada intento registra `iteration: 1..N`, `round: 0` y `unit: null`; su índice
por nodo continúa siendo contiguo. Suites participan una vez por iteración
cuando su bosque contiene hojas. Todos los intentos permanecen en reportes.

Una campaña con `N > 1` solo permite exit `0` si cada oportunidad ejecutada de
cada nodo fue `passed` y las demás policies ordinarias lo permiten. Cualquier
fallo, skip o bloqueo en cualquier iteración mantiene exit `1` aunque una
iteración posterior pase. El agregado visible conserva 9.1: un último pass
después de un estado distinto produce `flaky-pass`; un último no-pass conserva
su fallo o estado decisivo. No existe `--allow-repeat-flaky` ni promoción de un
resultado intermitente a éxito.

`--repeat` no recompila, no actualiza snapshots, no modifica la seed entre
iteraciones y no sustituye campañas externas que varíen explícitamente target,
seed, inputs o resource profile.

### 8.9 Sin fail-fast global

`testing.failNow` termina únicamente el nodo activo; no es una política del
runner. Tras registrar el resultado y completar cleanup, continúan hermanos y
raíces posteriores cuando el aislamiento lo permite.

Tondo 0.1 no define `--fail-fast`. Detener el runner dejaría hojas
seleccionadas sin ejecutar y exigiría otro estado y otra política de scheduling,
especialmente bajo `--jobs N`. Una edición posterior puede añadirlo únicamente
si reporta honestamente esos nodos y conserva una frontera determinista.

### 8.10 Órdenes de las tareas

En Tondo seguro no hay carreras de datos (16.15 del lenguaje), pero un test
puede depender del orden en que corren sus tareas: qué mensaje llega antes, qué
tarea toma un lock primero. `--schedules N`, con `N >= 1`, ejecuta la selección
completa `N` veces, cada una en un trabajador nuevo como en 8.8, y en cada una
las tareas corren en otro orden:

- todas en un solo thread;
- cuando varias pueden correr, corre la de más prioridad (PCT): cada tarea
  recibe una del generador sembrado al empezar, y en dos pasos que elige la
  seed, dentro de una escala que también elige, la que iba a correr pasa a
  tener menos que todas. Así, un orden que necesita que una tarea se detenga
  en unos pocos pasos concretos aparece con una probabilidad que no baja con
  la longitud del test. Una seed de cada cuatro elige en cambio al azar en
  cada paso, lo que en un test corto da más veces los órdenes intermedios. El
  generador también elige entre las operaciones listas de un `select`;
- cada tarea cede el paso tras cada llamada que puede esperar (11.10 del
  lenguaje), tras lanzar otra tarea, al soltar un lock y antes de escribir un
  `Atomic`, donde el orden entre tareas puede cambiar aunque nadie espere;
- como un planificador, ningún orden toma la misma tarea más de mil veces
  seguidas mientras otra puede ir: en la siguiente corre la que la sigue en
  prioridad, y la cuenta empieza otra vez. Así una tarea que pregunta con
  `tasks.checkpoint()` en un bucle hasta que otra la para no cuelga el test en
  ninguna seed, como no lo cuelga el runtime (11.15 del lenguaje), y todo orden
  en que una tarea va por delante menos de mil pasos sigue siendo posible.
  Si una tarea lleva mil turnos seguidos a la cabeza de la cola de las que
  pueden correr, le toca el siguiente, salvo que ese turno corresponda a la
  que sigue en prioridad, en cuyo caso le toca el de después.
- y en las ventanas que el sistema deja entre dos pasos que otra tarea puede
  ver: entre dar a un socket su dirección y escuchar en él, cuando su archivo
  ya está y una conexión se rechaza, y entre enviar una señal al propio
  programa y que llegue. Ahí la seed decide si la ventana dura unos
  milisegundos. En un orden dado por sus elecciones, que dure es una elección
  más. Si dura, las demás tareas corren antes y, si el reloj puede saltar,
  salta al siguiente temporizador antes de darles el turno. Aunque una espera
  externa impida el salto, las demás tareas conservan ese turno. Así, lo que
  en una ejecución normal pasa en microsegundos aparece en las primeras
  seeds, y la seed que lo muestra lo muestra otra vez.

La iteración `1` usa la seed de la invocación y cada iteración `i > 1` una seed
derivada (`pct-single-worker-v1`: SplitMix64 de `seed + i·0x9e3779b97f4a7c15`).
La salida humana nombra la seed de cada iteración y, para cada test que falla,
el comando que lo repite en el primer orden en que falló,
`tondo test --exact <id> --schedules 1 --seed <seed>`, y el que lo depura en
ese orden, `tondo debug --test <id> --schedule <seed>`. Una seed reproduce el
mismo orden mientras el test solo espere a sus propias tareas; el reloj, la red,
los archivos y los procesos siguen siendo los reales.

`--schedules all` no elige al azar: recorre las elecciones. Cada test corre en el
orden de sus primeras elecciones y luego en cada orden que difiere de los que corrió,
los de menos cambios primero, hasta agotarlos o hasta que falla, y dice cuántos
órdenes probó y si fueron todos. Las elecciones son las de esta sección: qué tarea
corre, qué operación lista toma un `select` y si un temporizador vence antes. El límite
con que SQLite espera un bloqueo no es una de esas elecciones: vence a su tiempo real.
Hace hasta 20 000 ejecuciones por test, o las de `--schedules all:<n>`; si quedan más lo
dice, y eso no es un fallo, pero tampoco prueba nada de los que faltan. Como un
planificador, un orden no toma la misma tarea, ni la primera operación lista de un
`select`, más de mil veces seguidas por sí mismo mientras otra puede ir: una tarea que
espera girando, o un `select` que encuentra cerrado un canal, deja ir a las demás en vez
de agotar el tiempo del test. Un fallo da su camino, con una elección repetida escrita
una vez, `0*1000`: `tondo test --exact <id> --schedules at:<elecciones>` lo repite y
`tondo debug --test <id> --schedule at:<elecciones>` lo depura.

Dos pasos de tareas distintas solo pueden cambiar lo que sale de ellos si tocan lo
mismo, y dos órdenes que difieren solo en lo demás son el mismo orden: `all` prueba
un orden de cada clase, y por eso dice `all that differ`, sin perder lo que saldría
de los demás. Los pasos tocan lo que los une: un cerrojo, un `Atomic`, un canal, un
`join`, un grupo, una colección de `std.sync`, la cancelación de una tarea. Todo lo
que llega fuera del programa (archivos, red, procesos, entorno, llamadas a C) cuenta
como una sola cosa, porque el programa no ve su identidad. Lo que escriben en la
consola no los une, y tampoco la memoria que dos tareas se pasen por `unsafe`: esa
no se ve, y un test que dependa de ella debe usar `--schedules <n>`.

El informe JSON da en `orders`, en cada intento, cuántos órdenes probó (`tried`), si
fueron todos (`complete`) y en cuál falló (`failed_at`, como `at:0.2.1`), que `tondo dap`
toma en `schedule` igual que una seed.

El reloj de estas ejecuciones es propio. Mientras las tareas solo esperan al tiempo o
unas a otras, el tiempo salta al siguiente temporizador cuando ninguna puede correr, y
que venza antes es una elección más, de modo que un timeout que llega antes que la
respuesta de otra tarea es un orden como cualquier otro. Mientras una tarea espera lo
que solo la máquina puede dar (la red, un proceso, la entrada, una señal, una llamada a
C), el tiempo no salta: pasa como en la máquina, para todas las tareas, y un límite
vence cuando vencería en una ejecución normal. Un servidor HTTP que espera a quien
llegue no cuenta como esa espera; quien le pregunta, sí. `time.now()` y
`time.unixTime()` dicen ese tiempo. La red, los archivos y los procesos siguen siendo
los reales.

`--schedules` es incompatible con `--repeat`, `--retry`, `--allow-flaky`,
`--list`, `--update-snapshots` y `--workers`, y con más de una iteración sigue la política
de campaña de 8.8: cualquier intento que no pase da exit `1`. Sin seed, el
runner elige una y la muestra.

Sin `--schedules`, `tondo test` prueba por sí mismo los órdenes de los tests
que lanzan tareas y no salen del programa. Un test que lanza tareas, él o lo que
llama (`tasks` en el informe), y que pasó en su ejecución normal sin llegar
fuera del programa, corre después como con `--schedules all`, con un
presupuesto: hasta 200 órdenes o 2 segundos, lo que llegue antes. Si uno falla,
el test falla con su camino, como en `--schedules all`; si el presupuesto no
basta, lo dice y no es un fallo. Un test que llega fuera del programa (archivos,
red, procesos, entorno, una base de datos, una llamada a C), en su ejecución
normal o en uno de los órdenes, no se prueba más: correrlo de nuevo cambiaría
lo de fuera, y la salida humana lo nota con `--schedules all`, que lo hace si el
test deja lo de fuera como lo encontró. El informe da en `outside` de cada
intento si llegó fuera, y en `orders` lo probado. No ocurre con `--schedules`,
`--repeat`, `--retry`, `--bench`, `--fuzz`, `--record`, `--list` ni
`--update-snapshots`; `--schedules 1` corre cada test en un solo orden.

### 8.11 Grabar los tests que fallan

`--record <dir>`, en Linux, ejecuta cada test seleccionado solo, en su
propio trabajador, y lo graba como `tondo run --record` (7.6 de la
toolchain): sus tareas en un solo thread, en el orden de la seed de
`--schedules` si la hay, o en el de la seed `0`, y lo que dio cada llamada
a la librería de C. Los tests se compilan como con `--debug`. Al final, la
grabación de cada test que falla queda en `<dir>/<id>`, el id con `.` en
lugar de `::` y `_` en lugar de lo que no es una letra, un dígito o un
punto, seguido de `-<iteración>` con más de una y de `-retry<ronda>` en un
reintento; las de los que pasan o se saltan se borran. La salida humana
nombra, tras el resumen, `tondo debug --replay <dir>/<id>` de cada una, y
con `--json` lo dice en la salida de error. Esa orden depura el test otra
vez, igual, con lo que leyó entonces: un fallo intermitente de CI se
depura en local. `--record` es incompatible con `--bench`, `--fuzz`,
`--coverage`, `--list`, `--watch`, `--target` y `--profile`.

### 8.12 Modelos

Un test que llama a `model.check`, `model.machine`, `model.follows` o
`model.watch` (biblioteca 14.43), en su cuerpo o a través de las funciones que
llama, comprueba un modelo, y `tondo test --models` ejecuta solo esos. Cada comprobación dice lo que encontró: el informe JSON lo da
en `models` de cada intento, con `kind`, cuántos estados, pasos y profundidad,
`never` y lo que se rompió, si algo se rompió. La salida humana nombra lo que un
modelo nunca hizo: los eventos que ningún estado de una máquina toma, y los pasos
del modelo que el código no dio, las propiedades que no dijeron nada
(`vacuous`) y el modelo que nunca sale de su primer estado. Con
`--schedules all`, los pasos y las propiedades, en ningún orden.

Una ejecución dice además lo que no probó. Un test que lanza tareas, él o lo que
llama, lleva `tasks` en el informe; si pasó sin `--schedules`, la salida humana
lo nota, porque pasó en un solo orden de ellas. Y `machines` en el informe da
cada función del programa que da el siguiente estado de un evento, como
`fn apply(state: S, event: E): S`, que ningún test pasa a `model.machine`, con
dónde está; la salida humana lo nota con el `tondo model` que escribe su test.
`tondo mcp` lo da en `next`.

## 9. Resultados, diagnósticos y salida

### 9.1 Estados de test y suite

Cuando la compilación termina correctamente y el runner puede producir un
reporte fiable, cada oportunidad de ejecución de un test o suite produce
exactamente uno de estos estados de intento:

| Estado | Significado |
|---|---|
| `passed` | La entrada devolvió `Unit` normalmente. |
| `skipped` | La entrada comenzó y solicitó skip explícito; cleanup terminó correctamente. |
| `failed-error` | Un error recuperable alcanzó el runner. |
| `failed-panic` | Ocurrió un pánico Tondo después de unwind. |
| `resource-limit` | Se agotó un presupuesto configurado. |
| `timeout` | Venció el límite wall-clock del runner. |
| `crashed` | El proceso terminó fuera del modelo de pánico, por ejemplo por una señal. |
| `infrastructure` | El propio runner dejó de ser fiable. |
| `blocked-setup` | No se invocó porque falló una suite ancestral seleccionada. |
| `blocked-skip` | No se invocó porque una suite ancestral solicitó skip. |

Cada intento se indexa desde `1` dentro de su nodo y registra la ronda que lo
produjo: `0` para la ejecución inicial y `1..N` para retries. En una ronda de
retry también registra la unidad que lo produjo. Un nodo puede participar
varias veces en una ronda porque unidades hoja independientes recorren los
mismos ancestros. `blocked-setup` y `blocked-skip` identifican
mediante `blocked_by` tanto el ID como el índice de intento de la suite que
conserva la causa o razón; no duplican su payload. Ninguno significa ignored ni
éxito; `blocked-skip` es neutral únicamente bajo la política default de skips.

Cada intento registra además `iteration`. Una invocación ordinaria o con retry
usa siempre `1`; repeat usa `1..N`, `round: 0` y ninguna unidad. Índice de
intento e iteración son conceptos distintos: el primero permanece local y
contiguo por nodo aunque una suite participe varias veces dentro de una ronda de
retry.

Para un intento de suite ejecutado, `phase` vale `setup` o `teardown` en un
fallo, `setup` en un skip propio y `null` al pasar o quedar bloqueado. Su
`passed` solo describe el lifecycle propio y no agrega resultados de
descendientes.

Las combinaciones de intento válidas son cerradas:

- `passed`, `blocked-setup` y `blocked-skip` siempre usan `phase: null`.
- `skipped` usa `phase: setup` en una suite y no tiene phase en un test.
- Cualquiera de los seis estados de fallo ejecutado puede usar
  `phase: setup`.
- `phase: teardown` admite `failed-panic`, `resource-limit`, `timeout`,
  `crashed` o `infrastructure`. No admite `failed-error`, porque `defer` es infallible desde
  el sistema de tipos, ni `skipped`, porque cleanup no puede omitir un resultado
  ya producido.

Un intento `skipped` conserva una razón explícita y una ubicación en `skip`; su
`failure` es `null`. `blocked-skip` conserva ambos campos en `null` y señala el
intento originario.

Después de cada ronda, el runner deriva un único estado agregado y un
`decisive_attempt` por nodo:

- Si el último intento es `passed` y todos los intentos son `passed`, el
  agregado es `passed` y el decisivo es el último.
- Si el último intento es `passed` y existe algún intento anterior distinto de
  `passed`, el agregado es `flaky-pass` y el decisivo es el último.
- Si el último intento no es `passed`, el decisivo es el intento ejecutado con
  fallo más reciente, si existe; en otro caso es el último intento. El agregado
  copia su estado.

Los seis estados de fallo ejecutado son `failed-error`, `failed-panic`,
`resource-limit`, `timeout`, `crashed` e `infrastructure`. Elegir el fallo ejecutado más
reciente impide que un bloqueo o skip posterior oculte un fallo previo todavía
no resuelto. `flaky-pass` solo existe como agregado; nunca es el estado de un
intento. Un nodo reejecutado únicamente porque pertenecía a una unidad de suite
y cuyos intentos pasaron todos sigue agregado como `passed`.

No existe skip estático, `ignored`, `expected-failure` ni
`passed-after-retry`. La única representación de intermitencia confirmada es
`flaky-pass` con todos sus intentos preservados.

La policy adicional de 8.8 se calcula después del agregado: bajo repeat, un nodo
solo satisface la campaña cuando todos sus intentos son `passed`. Esta policy no
inventa otro estado ni cambia el intento decisivo.

### 9.2 `assert` y fallo inmediato

`assert(false)` conserva el pánico `P0007`. Dentro de un test, el runner lo
clasifica como `failed-panic`; dentro de setup o teardown hace fallar esa fase de
suite. No introduce un segundo código ni una excepción recuperable.

`testing.failNow(message)` es una assertion fallida incondicional con resultado
estático `Never`. Produce el mismo `P0007`, ejecuta el mismo unwind y no detiene
hermanos ni cambia la política del runner. Existe para expresar intención y
control de flujo sin escribir `assert(false, message)`.

La representación fuente de la condición, el mensaje, la ubicación y el stack
trace se conservan según la especificación base. Una librería puede construir
mensajes mejores, pero no alterar el terminal.

### 9.3 Logs y captura de output

Logs, stdout and stderr are captured separately for every suite or test
attempt. Each `testing.log(message)` adds the exact `String` as a new record,
without an implicit prefix, level, timestamp or newline.

Stdout and stderr preserve arbitrary bytes, including all `Writer` and codec
writer routes. Each stream is represented by the closed object
`{"encoding":"utf8","data":"..."}` for valid UTF-8, or
`{"encoding":"base64","data":"..."}` otherwise. Empty output always uses
`{"encoding":"utf8","data":""}`. Encoding is selected over the complete
attempt stream after concatenation, so a UTF-8 scalar may span writes or suite
setup and teardown. Base64 uses the standard alphabet, required padding, no
whitespace and zero unused bits; UTF-8 data encoded as Base64 is noncanonical
and rejected. Unknown fields, encodings and malformed payloads are rejected.
No replacement characters or implicit transcoding are introduced. Output
quotas count original bytes before encoding; each write admits its complete
delta before publishing any byte. A runner quota cannot be recovered as an
I/O or codec error. Human output labels binary payloads with `[base64]` and
prints their encoded data. El modo humano:

- Muestra siempre la identidad y el estado.
- Muestra owners y los tags por intento no vacíos de nodos fallidos, skipped o
  `flaky-pass`; para un nodo bloqueado muestra la metadata del intento causal,
  no la duplica.
- Muestra descriptors de artifacts y snapshots no `matched` de nodos fallidos,
  skipped, `flaky-pass` o repeat-inestables; nunca vuelca bytes arbitrarios.
- Muestra siempre la razón y logs de nodos `skipped`.
- Muestra todos los intentos, con logs y output separados, de un nodo
  `flaky-pass` o cuyo agregado termina en fallo.
- Muestra por intento el número de dominios y su tiempo virtual final cuando
  `virtual_time` no está vacío; nunca lo rotula como duración real.
- Oculta tags, artifacts, snapshots matched, logs y output de entradas que
  pasan salvo `--show-output`.
- Nunca intercala bytes de dos entradas.

La lista humana muestra cada ID con sus owners estáticos no vacíos. No muestra
tags porque `--list` no ejecuta código.

El output de procesos hijos solo pertenece a la captura si el programa lo
redirige explícitamente a los streams Tondo. Heredar descriptores del runner no
constituye captura conforme.

El diagnóstico que el runner construye para error, pánico, timeout o
infraestructura pertenece a `failure`; no se añade artificialmente al
`stderr` capturado del programa.

En una suite, cada stream concatena los bytes producidos por su setup y por su
teardown posterior en ese orden, sin incluir output de descendientes. Si la
suite queda `blocked-setup` o `blocked-skip`, ambos streams y sus logs están
vacíos. Los logs de una suite ejecutada siguen el mismo orden setup-teardown y
no incluyen logs de descendientes.

Cada intento mantiene buffers, tags, artifacts, snapshots y payloads propios.
La presentación nunca concatena dos intentos como si fueran una sola ejecución;
incluso con `--show-output` conserva sus índices, iteraciones y rondas.

### 9.4 Tags de ejecución

Cada entrada comienza con un `Map[String, String]` vacío y privado.
`testing.tags(values)` fusiona sus pares en el mapa del envelope activo. La
llamada completa es atómica:

- Una key nueva conserva el `String` exacto recibido.
- Repetir la misma key con el mismo valor es idempotente.
- Si una o más keys ya tienen otro valor, no se fusiona ningún par y la llamada
  produce `P2002` para la key conflictiva menor por bytes UTF-8. El valor
  anterior se conserva; nunca existe last-write-wins.
- Si el crecimiento de keys/values UTF-8 no cabe en el presupuesto de output,
  no se fusiona ningún par y el nodo termina como `resource-limit`.
- Un par idempotente no vuelve a cargar bytes al presupuesto; un mapa vacío es
  un no-op.
- Llamadas desde tasks distintas comparten las mismas reglas. Keys distintas no
  entran en conflicto y el reporte las ordena por bytes UTF-8.
- La operación conserva su significado durante cleanup mientras el envelope
  siga activo.

La operación valida conflictos, calcula el delta de presupuesto y publica el
nuevo mapa en un único punto de linearización dentro del envelope. Como el
lenguaje no fija el orden de avance de tasks concurrentes, código que necesite
determinar qué writer de una misma key se observa debe sincronizarlos; sin
sincronización el resultado sigue siendo un fallo `P2002`, pero la llamada que
lo descubre puede variar.

Los tags de una suite pertenecen únicamente a esa suite. No se heredan, copian
ni mezclan en sus descendientes. Un nodo bloqueado nunca tuvo envelope y
conserva `tags: {}`. Un nodo fallido o skipped conserva los tags registrados
antes de completar su cleanup.

El contenido registrado no concede capabilities ni se interpreta para cambiar
identidad, estado, owners, selección, shard, orden o exit status. La operación
sí puede terminar el nodo con `P2002` o agotar su presupuesto. Los tags son
metadata no confiable escrita por el propio test; una integración no puede
interpretar una key como autoridad de seguridad.

### 9.5 Duración

Una implementación puede mostrar duración como metadato informativo. La duración
wall-clock no forma parte del resultado semántico, del orden ni del reporte
JSON canónico reproducible. El exportador JUnit sí incluye duración observada
por intento porque ese formato es un artefacto operacional no canónico.

El tiempo virtual no es duración operacional: `virtual_time.elapsed_ns` describe
el estado determinista de cada dominio y sí pertenece al intento canónico. Un
test puede avanzar horas virtuales y consumir milisegundos reales; ninguna de
las dos magnitudes sustituye a la otra.

### 9.6 Exit status

`tondo test` utiliza:

| Exit | Condición |
|---|---|
| `0` | Compilación correcta, ningún agregado falló, quedó `blocked-setup` ni es `flaky-pass`, y todo skip se permite por la política default; o selección vacía solicitada con `--allow-empty`. `--allow-flaky` elimina únicamente la condición `flaky-pass`. Una campaña repeat con count mayor que uno exige además que todos los intentos sean `passed`. |
| `1` | Error al materializar inputs del plan, error de compilación, selección vacía no permitida, algún agregado falló/quedó `blocked-setup`, existe `flaky-pass` sin `--allow-flaky`, `--deny-skips` encontró `skipped`/`blocked-skip`, una campaña repeat con count mayor que uno observó cualquier intento no `passed` o falló una comprobación de snapshot, o un benchmark empeoró más que `--max-regression` (10.4). |
| `2` | Uso inválido de CLI. |
| `3` | Fallo interno del toolchain, pérdida de fiabilidad o imposibilidad de serializar/publicar un output solicitado. |
| `4` | La invocación fue interrumpida externamente y el runner recuperó su aislamiento dentro del grace period. No existe reporte completo. |

Un test que llame a APIs de proceso no puede elegir el exit status del runner.
Un estado `infrastructure` que todavía permite un reporte íntegro usa exit `1`;
si el runner no puede garantizar ni serializar ese reporte, usa exit `3`.
`--deny-skips` solo modifica el exit status: no falsifica un skip como failure ni
altera los estados o contadores canónicos. De igual modo, `--allow-flaky` solo
modifica el exit status y la proyección JUnit de policy; nunca cambia
`flaky-pass`, `decisive_attempt` ni los intentos.

Actualizar snapshots convierte únicamente `missing`/`mismatched` alcanzados en
`created`/`updated`; no neutraliza assertions, errores ni otros terminales. La
publicación de snapshots o artifacts que no puede completarse usa exit `3` y no
presenta sus outputs como completos.

### 9.7 Artifacts y snapshots por intento

`testing.attach(name, mediaType, data)` copia el `Array[Byte]` exacto al
artifact store del runner y añade un descriptor al intento activo. `name` es un
`String` no vacío sin `/`, `\` ni ningún scalar Unicode de categoría general
`Cc`; se compara por bytes UTF-8 sin normalización. `mediaType` conserva sus
bytes ASCII y usa esta gramática cerrada, sin whitespace ni parámetros:

~~~abnf
media-type = token "/" token
token      = 1*(ALPHA / DIGIT / "!" / "#" / "$" / "&" / "'"
               / "*" / "+" / "-" / "." / "^" / "_" / "`" / "|" / "~")
~~~

Por ejemplo, `application/json` e `image/png` son válidos. El runner no
normaliza case ni interpreta el tipo.

Cada nombre puede registrarse una vez por intento. Duplicarlo produce `P2006`
`test-artifact-conflict`, incluso si los bytes coinciden: un nombre representa
una evidencia, no un log acumulativo. La llamada copia antes de retornar,
calcula SHA-256 y tamaño y publica el descriptor en un único punto de
linearización. Los blobs se guardan por contenido, por lo que attachments
distintos pueden compartir bytes físicos sin compartir identidad.

El artifact store:

- Usa `tondo-test-artifacts-0.1/1` y objetos inmutables
  `objects/<sha256-lowercase>`.
- Publica un manifest canónico que relaciona intento, nombre, media type, hash,
  tamaño y object path lógico.
- El manifest no añade paths físicos, timestamps ni owners del filesystem. Los
  objects conservan exactamente el payload que el test entregó.
- Es un output explícito del runner; nunca se sube a red ni se incrusta como
  Base64 en JSON o JUnit.
- Escribe cada objeto y el manifest mediante reemplazo atómico. Un blob completo
  sin manifest puede quedar huérfano tras interrupción y no constituye
  evidencia referenciada.

`testing.snapshot(name, value, ignore:, matches:, replace:)` compara un valor
con el archivo `<name>.snap` del test o suite que lo alcanza (15.7) y devuelve
`Unit`. `name` usa la misma gramática que attachments. El texto comparado es:

- para un `String`, el texto exacto, sin normalizar newline, Unicode ni
  whitespace;
- para cualquier otro valor, el JSON que `json.encode` escribe para él,
  indentado con dos espacios y con las claves de cada objeto ordenadas por
  bytes UTF-8. Todo tipo cuyas partes admiten JSON implementa `serialization.Encode` sin
  escribir nada (14.7 de la librería estándar); un valor sin `serialization.Encode` es
  un error de compilación.

```tondo
test createsOrder {
    let order = shop.createOrder(cart)?
    testing.snapshot(
        "order",
        order,
        ignore: ["createdAt"],
        matches: ["id": r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"],
    )
    testing.snapshot("log", output, replace: [r"\d+ms": "[time]"])
}
```

`ignore: Array[String]` y `matches: Map[String, String]` miran dentro de ese
JSON; con un `String` son un error de compilación. Una ruta de una sola clave,
como `"createdAt"`, alcanza esa clave a cualquier profundidad. Una ruta con
puntos, como `"user.id"` o `"items.*.id"`, parte de la raíz, y cada segmento es
una clave, un índice o `*`, que es cualquiera de ellos.

- Un valor que alcanza `ignore` se guarda como `"[ignored]"`.
- Un valor que alcanza `matches` debe cumplir entero su patrón de `std.regex`,
  sin escribir `^` ni `$`: un string por su texto, cualquier otro valor por su
  JSON. Se guarda como `"[matches <patrón>]"`, así que el valor concreto puede
  cambiar entre ejecuciones. Si no lo cumple, el test falla con `P2007`
  nombrando la ruta, el valor y el patrón, también al actualizar.
- Si `ignore` y `matches` alcanzan el mismo valor, gana `ignore`. Una ruta que
  no alcanza nada no hace nada.

`replace: Map[String, String]` sustituye en el texto final, en el orden escrito,
cada coincidencia de cada patrón por su texto, que se toma literal. Sirve sobre
todo para un `String`, donde lo que varía no está bajo una clave. Una ruta vacía
o un patrón inválido produce `P2008`.

En modo normal:

- Una entrada idéntica registra `matched`.
- Una entrada ausente registra `missing` y produce `P2007`
  `test-snapshot-mismatch`.
- Una entrada distinta registra `mismatched`, conserva hashes esperado/actual y
  produce el mismo pánico.

El pánico sigue el unwind ordinario y puede ocurrir en test, setup, teardown o
helper. La representación humana puede mostrar un diff acotado; el snapshot
esperado completo no se copia al reporte.

Cada key puede comprobarse una vez por intento. Una segunda llamada o un nombre
inválido produce `P2008` `test-snapshot-conflict`. Tasks concurrentes pueden
usar nombres distintos; los descriptores finales se ordenan por nombre.

Con `--update-snapshots`, `missing` se vuelve `created` y `mismatched` se vuelve
`updated` sin producir pánico. `matched` permanece igual. El runner:

1. Lee el store previo como input test-only antes de ejecutar.
2. Conserva archivos no alcanzados; nunca elimina snapshots por ausencia.
3. Guarda los valores nuevos y solo escribe sus archivos después de una
   invocación completa sin otros fallos, skips, bloqueos ni interrupción.
4. Reemplaza atómicamente cada archivo; si no puede escribirlos todos, usa
   exit `3` y no declara actualización completa.

Update es incompatible con retry, repeat, shard y orden random y exige
`--jobs 1`; sí puede utilizar un selector explícito para revisar una key
concreta. No existe actualización ambiental, automática en CI ni
`accept-on-failure`.

Artifacts y snapshots pertenecen al intento que alcanzó la operación, no se
heredan entre suites/tests ni se fusionan entre retries o iteraciones. Sus bytes
y contadores consumen los límites de 7.8.

### 9.8 Modelo interno

El runner mantiene una única representación validada
`tondo-test-report-0.1/1`: un bosque de descriptors de suite y test, cada uno
con su lista ordenada de `attempts`, estado agregado y `decisive_attempt`, más
el `execution_plan`, la policy y el `summary` derivado. Los reporters humano,
JSON y JUnit consumen este árbol; no pueden volver a inferir estados,
causalidad, conteos ni retries a partir de logs o completion order.

El modelo interno conserva, por intento, `index`, `iteration`, `round`,
`unit`, `status`, fase de suite, `blocked_by`, failure/skip, tags, logs,
stdout/stderr, artifacts, snapshots y observaciones de tiempo virtual. Las
reglas de 9.1 se aplican antes de publicar el árbol: índices contiguos,
attempts no vacíos, fases permitidas, payloads mutuamente excluyentes y
causalidad que apunte a una suite y a un intento existente. `summary` es una
partición exacta de los nodos y cuenta artifacts/snapshots sin deduplicar
objetos físicos. Un árbol con schema desconocido, IDs duplicados, referencias
rotas, status no derivado o summary inconsistente se rechaza completo.

Los trabajadores informan al runner de cada entrada mientras la ejecutan; ese
protocolo es interno al toolchain y no forma parte del contrato.

## 10. Contrato de `tondo test`

Interfaz mínima:

~~~text
tondo test [<project>... | --project <dir>]
           [--filter <text> | --glob <pattern> | --exact <node-id>...]
           [--codeowners <auto|none|path>]
           [--shard <index/count>]
           [--order <canonical|random>]
           [--seed <hex-u64>]
           [--list]
           [--jobs <positive-int>]
           [--timeout <seconds>]
           [--retry <non-negative-int>]
           [--repeat <positive-int>]
           [--schedules <positive-int>]
           [--watch]
           [--artifacts <path>]
           [--exec <command>]
           [--update-snapshots]
           [--diagnostic-format <human|json>]
           [--test-format <human|json|events>]
           [--json]
           [--report <json|junit|coverage|lcov|markdown|html>=<path>]...
           [--coverage]
           [--bench [--bench-time <seconds>] [--save-baseline <name|path>]
                    [--baseline <name|path> | --against <revision> | --compiler <tondo|revision>
                     | --series <base>..<head> [--fresh]]
                    [--max-regression <percent> [--regression-by <time|instructions>]]
                    [--layouts <n>]]
           [--profile <cpu|instructions|memory>]
           [--fuzz [--fuzz-time <seconds>] [--fuzz-timeout <seconds>]
                   [--fuzz-memory <MiB>] [--fuzz-corpus <dir>]]
           [--show-output]
           [--deny-skips]
           [--allow-flaky]
           [--allow-empty]
~~~

`--project <dir>`, o el primer argumento, selecciona una raíz convencional. Si
se omite, se usa el directorio actual. Con varios proyectos antes de las
opciones, prueba cada uno a su vez con las mismas opciones, bajo una línea
`== <proyecto>`, y falla si uno falla: un comando juzga así todos los
benchmarks de un cambio, como `tondo test bench/tondo examples/* --bench
--compiler HEAD --regression-by instructions --max-regression 2`. Lo que
escribe un reporte, una línea base o un flujo de datos (`--report`,
`--save-baseline`, `--test-format`, `--json`, `--watch`, `--list`) toma un
proyecto cada vez. No existe un archivo de plan: los
defaults viven en el toolchain y los flags los cambian para la invocación.

### 10.1 Defaults y trabajadores

`tondo test` funciona sin que el usuario mantenga un archivo de plan. El runner
descubre el proyecto por layout convencional y `tondo.toml` y fija en memoria
sus defaults: CODEOWNERS automático, orden canónico, un trabajador, timeout de
60 segundos por entrada, una campaña sin retry ni repeat y el artifact store
content-addressed. Los flags de la invocación cambian selector, shard,
orden/seed, jobs, timeout, retry, repeat, presentación y paths de salida solo
para esa invocación.

`--artifacts` puede elegir un root físico alternativo para los objetos de esa
invocación, pero no cambia el formato ni el límite cerrado por el plan. Las
snapshot stores declaradas se cargan como inputs inmutables antes de ejecutar;
sus hashes entran en la identidad del reporte y una ruta ausente solo se crea
en `--update-snapshots`.

Las hojas se ejecutan en trabajadores según 7.1; `--jobs N` mantiene hasta `N`
a la vez, y las hojas de una misma suite de nivel superior van al mismo
trabajador. El runner conserva el único modelo de resultados y recibe de los
trabajadores únicamente evidencia ya observada (logs, tags, stdout/stderr,
artifacts, snapshots y candidatos de update). Al vencer un timeout termina el
grupo de procesos del trabajador y el intento queda `timeout`; nunca se deja una
hebra de usuario ejecutándose en segundo plano.

`--update-snapshots` ejecuta en orden canónico y un solo job. Los valores se
acumulan en una `SnapshotUpdateStage` privada y solo se publican con rename
atómico después de que todos los intentos hayan pasado; un fallo, timeout o
interrupción descarta la stage completa. El reporte conserva
`before_sha256`, `after_sha256` y `published` para hacer auditable la
transacción.

Reglas:

- Sin `--project`, el toolchain usa el directorio actual y descubre `src/`,
  `tests/` y el `tondo.toml` opcional antes de materializar un plan cerrado.
  `--project` selecciona otra raíz convencional.
- `--filter`, `--glob` y `--exact` seleccionan ejecución, no compilación, y
  siguen 8.2.
- `--codeowners auto` es el default y sigue 5.7.
- `--shard` sigue 8.3 y `--order`/`--seed` siguen 8.4.
- `--list` no ejecuta bodies ni genera código: le basta el análisis de los
  tests. No admite `--show-output`, `--deny-skips` ni un
  reporte `junit`; tampoco admite `--retry`, `--repeat`, `--allow-flaky`,
  `--artifacts`, `--exec` ni `--update-snapshots`.
- `--exec <command>` ejecuta cada trabajador bajo una orden, como
  `go test -exec`: el toolchain parte `<command>` en palabras por los
  espacios, sin intérprete, y ejecuta esas palabras seguidas del ejecutable
  de los tests, y de qemu antes de él cuando es de otra máquina. Sirve para
  examinar los tests con las herramientas del sistema, como
  `--exec "perf record -g"`, `valgrind` o `strace -f`. La orden debe ejecutar
  el programa que recibe con su entorno, su entrada y su salida tal cual: el
  protocolo de los trabajadores no cambia. Lo que la orden misma escribe va
  a los archivos que ella nombra, como `perf stat -o <archivo>`: la salida
  de los trabajadores la recoge el runner. Sí admite los tres selectores,
  sharding, orden y reporte `json`.
- `--checks` corre el ejecutable de los tests con `TONDO_CHECKS=1` (toolchain
  7.17): a la vez todas las comprobaciones que no piden otro build, y un ciclo
  en el orden de los locks falla con `P0019`, donde sin ella solo se avisa.
- `--heap-check` corre el ejecutable de los tests con `TONDO_HEAP_CHECK=1`
  (toolchain 7.17): un test que toca un bloque del heap ya liberado, en el
  runtime o en el código de C al que llama, falla en ese toque, con la pila
  que lo tocó y la que lo liberó.
- `--jobs` vale `1` por defecto.
- `--timeout` acepta un número positivo de segundos y aplica por test hoja y por
  fase activa de suite, no al tiempo total del subárbol.
- `--retry` aparece como máximo una vez, acepta únicamente un entero decimal
  canónico no negativo dentro del límite estructural publicado y sigue 8.7:
  `0` o un dígito `1..9` seguido de dígitos, sin signo, padding, separadores ni
  whitespace. El default es `0`; los retries reutilizan la compilación y nunca
  recompilan entre intentos.
- `--repeat` aparece como máximo una vez, acepta un entero decimal canónico
  positivo dentro del límite estructural publicado y sigue 8.8. El default
  efectivo es `1`; un valor explícito `1` es válido y conserva la misma
  ejecución, policy y schema que omitirlo. La opción sigue siendo incompatible
  con `--retry` y `--allow-flaky`, incluso con valor `1`.
- `--schedules` aparece como máximo una vez, acepta un entero decimal canónico
  positivo y sigue 8.10.
- `--artifacts` selecciona el root lógico de
  `tondo-test-artifacts-0.1/1`. Sin la opción se usa el directorio de artifacts
  del target declarado por el toolchain. El path efectivo nunca entra en el
  reporte; el store sí es un output planificado y sujeto a colisiones.
- `--update-snapshots` sigue 9.7. Exige `--jobs 1 --order canonical`, rechaza
  `--shard`, `--retry`, `--repeat` y `--allow-flaky`, y nunca se activa mediante
  environment, configuración de CI o ausencia de un snapshot.
- `--deny-skips` conserva resultados y reporte, pero usa exit `1` si cualquier
  suite/test queda `skipped` o `blocked-skip`.
- `--allow-flaky` conserva el estado e historial y solo permite exit `0` y una
  proyección JUnit no roja cuando los demás resultados lo permiten.
- `--test-format human` es el default interactivo.
- `--test-format json` emite exactamente un reporte
  `tondo-test-report-0.1/1`, o una lista `tondo-test-list-0.1/1` con `--list`.
  `--json` es lo mismo que `--test-format json`.
- `--test-format events` emite, mientras los tests corren, una línea JSON por
  pasada y por cada inicio y final de suite o test, y el reporte como última
  línea (15.9). Con `--list` emite la lista como `json`.
- `--report` es repetible y escribe el resultado de la misma ejecución sin
  volver a compilar ni ejecutar. Se divide por el primer `=`; format y path
  vacíos son inválidos.
- `--report json=<path>` escribe exactamente los mismos bytes que el JSON
  correspondiente de `--test-format json`.
- `--report junit=<path>` escribe `tondo-junit-report-0.1/1` según 15.5.
- `--report coverage=<path>` escribe `tondo-coverage-0.1/1` y
  `--report lcov=<path>` lo mismo como tracefile de LCOV (15.10); `--coverage`
  escribe tras el resultado humano qué parte del código se ejecutó (10.3).
  Cualquiera de los tres compila los tests contando lo que se ejecuta.
- Dos reportes no pueden resolver al mismo output ni sobrescribir un input,
  source, manifest, lockfile, snapshot store, artifact store u otro producto
  declarado. Cada archivo se publica atómicamente después de completar su
  serialización.
- Los diagnostics de compilación conservan `--diagnostic-format` y su schema
  propio; no se insertan como strings ambiguos dentro de resultados de test.
- Opciones desconocidas, repetidas cuando no son repetibles o combinaciones
  incompatibles terminan con exit `2` sin compilar.

El toolchain valida todas las opciones antes de compilar y sin ejecutar ningún
body; después compila, descubre las hojas, las selecciona, las ordena y reparte
y las ejecuta en trabajadores. JSON y JUnit se publican solo después de
ensamblar el resultado canónico. Retries/repeat,
snapshots, CODEOWNERS y timeout se ejecutan dentro de esa misma campaña y
quedan reflejados en el reporte; no existe una segunda ruta de ejecución para
estas políticas.

Un argumento `--codeowners` sintácticamente inválido es uso de CLI y termina con
exit `2`; un archivo seleccionado que falta, no puede leerse o no cumple 5.7 es
un input de proyecto inválido y termina con exit `1` antes de compilar.
Un glob mal formado, un entero de retry/repeat inválido o una combinación
prohibida con `--list` o `--update-snapshots` termina con exit `2` antes de
compilar.

Si un output solicitado no puede serializarse o publicarse después de ejecutar,
el comando termina con exit `3` y no presenta el conjunto de reportes como
completo. Un JSON ya publicado debe continuar siendo byte a byte válido; el
toolchain no deja archivos parciales ni finge atomicidad entre paths distintos.

### 10.2 `--watch`

`--watch` ejecuta los tests seleccionados y después, cada vez que cambian los
archivos que lee el build de tests, vuelve a compilar y ejecuta los que el
cambio puede afectar, hasta que la invocación se interrumpe (7.10), con exit
`4`. Atiende un cambio cuando los archivos dejan de cambiar. Un test está afectado si su archivo cambió, o si su módulo o los módulos
que importa su archivo alcanzan, por los imports del programa, un módulo con
un archivo cambiado. Cualquier otro cambio, como el del manifest o un archivo
que desaparece, afecta a todos. Si el cambio no afecta a ninguno, no hay
ejecución.

Cada ejecución es una invocación completa con el formato pedido: con `json`,
un reporte por línea; con `events`, sus eventos, que acaban en su `report`.
Lo que no compila escribe sus diagnósticos y el reporte de 15.6, y la
invocación sigue esperando cambios. La selección de cada ejecución es la de
`--exact` con sus tests. `--watch` no admite `--list`, `--update-snapshots`
ni `--report`.

### 10.3 Cobertura

Con `--coverage` o un reporte de cobertura, el build de tests cuenta lo que
se ejecuta del código propio del proyecto: sus fuentes, no sus tests, sus
dependencias ni la stdlib. Cuenta tres cosas:

- Las líneas: cada vez que empieza a ejecutarse una sentencia escrita en ella,
  el valor final de un bloque o el cuerpo de un brazo de `match`; la cabecera
  de un bucle, cada vez que se comprueba. Las demás líneas de una sentencia
  que ocupa varias no cuentan aparte.
- Las funciones: cada llamada. Las que no son genéricas se compilan aunque
  nada las llame, así que cuentan cero; una genérica que ningún test
  instancia no aparece.
- Los caminos de cada rama: `then` y `else` de un `if` (también el `else` que
  no se escribió), cada brazo de un `match`, por su patrón, `evaluated` y
  `short-circuited` de `and` y `or`, y `value` y `none` de `??` y de `?.`: el
  valor que miran estaba, o no estaba (`error` en vez de `none` sobre un
  resultado).

Cada trabajador escribe sus cuentas al terminar y el runner las suma; una
línea o un camino que nada ejecutó cuenta cero. Un trabajador terminado a la
fuerza, por un timeout, pierde sus cuentas. Los archivos de otro sistema que
el del build (6.8 del lenguaje) no se compilan, así que no cuentan como
código sin ejecutar: el resumen y los reportes los nombran aparte, como no
compilados en este sistema.

### 10.4 Benchmarks

Un benchmark es un `test` que mide: llama a `testing.bench(name, body)` en su
propio cuerpo, también dentro de un `if` o de un `for`. El análisis lo sabe sin
ejecutar nada, igual que conoce el árbol, y la lista (15.4) marca cada test con
`bench`. `testing.bench` en cualquier otro lugar, en una función, una closure,
un `defer` o el setup de una suite, es `E2006`: un test es un benchmark, o no lo
es, por lo que dice su cuerpo.

~~~tondo
test parsing {
    for size in [10, 1_000] {
        let text = document(size)
        let parsed = testing.bench("parse {size}", () => json.parse(text))?
        assert(json.encode(parsed)? == text)
    }
}
~~~

Sin `--bench`, un benchmark es un test más: cada `bench` ejecuta su cuerpo una
vez, así que un benchmark que se rompe falla como cualquier test. `bench` da lo
que dio esa ejecución: el valor del cuerpo, como `T` si el cuerpo no puede
fallar y como `T ! E` si puede, o su error. El benchmark comprueba con él su
respuesta, para que un cambio que hace el cuerpo más rápido porque deja de
hacer su trabajo falle en vez de medirse como una mejora; al comparar dos
compiladores con `--compiler`, el lado que da otra respuesta falla su test y no
da fila:

~~~tondo
test sums {
    let numbers = (0..1_000).collect()
    assert(testing.bench("sum 1000", () => numbers.sum()) == 499_500)
}
~~~

`--bench` ejecuta solo los benchmarks de la selección, uno a uno, en el build
optimizado que no cuenta nada y sin lo que `tondo test` mira por su cuenta, las
actualizaciones perdidas y el orden de los locks (8 del toolchain): mide el
programa como corre fuera de los tests. No admite `--debug`, `--coverage` ni un
reporte de cobertura, `--jobs`, `--retry`, `--repeat`, `--allow-flaky`,
`--schedules` ni `--update-snapshots`. Con `--bench`, cada `bench` mide así, y
después hace la ejecución cuyo valor da, que no se mide; si una ejecución
medida falla, `bench` da su error sin hacer otra:

1. Calienta durante una décima parte de su tiempo, entre 50 ms y 1 s,
   ejecutando el cuerpo en tandas que doblan las de la anterior.
2. Con la última tanda calcula cuántas ejecuciones caben en una muestra para
   tomar 50 muestras en `--bench-time` segundos, 3 por defecto; si una
   ejecución es lenta, toma una por muestra y las muestras que caben en ese
   tiempo, nunca menos de 5.
3. Toma las muestras: el tiempo de cada tanda entre sus ejecuciones, sin
   nada que lo cuente.
4. En Linux, si el sistema deja que un programa se cuente a sí mismo
   (`kernel.perf_event_paranoid` de 2 o menos), ejecuta tantas ejecuciones como
   cinco muestras contando lo que el procesador ejecuta del programa fuera del
   kernel, en todos los hilos que tiene al empezarlas y en los que empiecen
   mientras tanto, aunque ya hayan acabado, y no en los procesos que arranque:
   las instrucciones y los ciclos, los saltos que predice mal y las lecturas que
   fallan en la primera caché de datos y en la de instrucciones, las que el
   procesador cuenta. Las cuenta aparte de las muestras porque contarlas hace
   más lento cada cambio de hilo de los que cuenta: el tiempo es el del
   programa. Las instrucciones no cambian con dónde cae el código, como sí el
   tiempo; los fallos dicen por qué cambió el tiempo cuando ellas no. Donde el
   kernel no pasa los contadores a los hilos nuevos, como antes de Linux 5.13,
   repite esas ejecuciones, cuatro veces como mucho, si al acabarlas hay un hilo
   que no estaba.
5. Ejecuta una tanda más, que cuenta las asignaciones de memoria y sus bytes:
   las del heap y, aparte, los valores que hacen las regiones (7.18 del
   toolchain). Antes ejecuta el cuerpo una vez contando, sin que cuente, para
   que la región de un bucle, que guarda su trozo de una tanda a otra, cuente
   desde su vuelta siguiente.

Lo que da cada ejecución medida se conserva, como con `testing.keep`, para que
el optimizador no elimine su cálculo. El timeout de la entrada (7.8) cuenta de
nuevo desde que termina cada benchmark. Un cuerpo que falla termina su
benchmark sin medidas, y `bench` devuelve ese error; un pánico termina el test,
como siempre.

`testing.allocations(body)` ejecuta el closure una vez y da cuántas veces
asignó memoria, en el heap o en una región, como un `Int`, en la tarea que lo
llama: las tareas que empieza cuentan las suyas, y los tests que corren a la
vez, también. Es la suma de las dos cifras de la línea de un benchmark, la del
heap y la de las regiones, no `allocs/op` solo; `testing.heapAllocations(body)`
cuenta solo el heap, lo que dice `allocs/op`. El closure se hace antes de que
empiece la cuenta, y lo que da se conserva, como con `testing.keep`. Cuenta en
el build de los tests, que es optimizado salvo con `--debug`, como el de
`--bench`: un test con `assert(testing.allocations(() => receipt(lines)) <= 7)`
mantiene una función en las asignaciones que hace ahora, vayan donde el
optimizador las ponga, y falla cuando el compilador o el código hacen más. La
única excepción es el texto de más de siete bytes que una función copia al
volver para que una colección suya se quede en su región (7.18 de
toolchain): la copia es una asignación que el heap no hacía, y cuenta una
más con regiones que sin ellas.

El reporte (15.11) da por cada benchmark las ejecuciones de cada muestra, los
nanosegundos por ejecución de cada muestra, su mediana, media, mínimo, máximo y
desviación (la mediana de las distancias a la mediana, que una muestra
retrasada por otra cosa no estira), las asignaciones y bytes por ejecución,
los del heap y los de las regiones, las regiones que una ejecución prepara y
las que llegaron a tener memoria, y las instrucciones y ciclos por ejecución
donde se contaron; y una vez por invocación, el tiempo de cada benchmark y la
máquina. Preparar una región son unas escrituras en el código de la función,
que el build que mide no cuenta sin pagarlas: `--bench` construye además los
tests con una llamada al runtime donde una función prepara sus regiones, y
los ejecuta un momento antes que los otros para contarlas; sin regiones
(`--no-lifetimes`) no hay qué contar. Una región que se prepara y no se usa
cuesta a cada llamada sin ahorrar nada. La salida para personas pone bajo la
línea de cada test una línea por benchmark, con lo que hizo en regiones tras
lo del heap cuando hizo algo, y las regiones que preparó cuando preparó
alguna:

~~~text
test app::unit::app::parsing ... ok
  parse 10       1.973 µs/op  ±0.5%  51 allocs/op  1685 B/op  24.1k ins/op
  parse 1000     173.3 µs/op  ±0.4%  4017 allocs/op +2000 in regions  85613 B/op +224000 in regions  2.13M ins/op
  decode struct  1.164 µs/op  ±0.2%  2 allocs/op  280 B/op  26 regions set up/op, 0 used  18.1k ins/op
~~~

Las medidas se comparan con una línea base:

- `--save-baseline <name>` escribe lo que midieron los benchmarks en
  `target/bench/<name>.json` del proyecto (15.12); un argumento con `/` o que
  termina en `.json` es la ruta del archivo.
- `--baseline <name>` compara con una línea base guardada, que nombra igual.
  Si se midió en otra máquina, la comparación mide también la diferencia
  entre máquinas: el reporte dice dónde se midió.
- `--against <revision>` compara con la revisión de git del repositorio del
  proyecto que nombra, como `main` o `origin/main`: extrae sus archivos, una
  vez por commit en la caché, compila sus tests como estos, y ejecuta cada
  unidad (8.7) en ellos y en estos, en la misma máquina, en cuatro rondas que
  alternan cuál va primero, cada una con la cuarta parte de `--bench-time`;
  las muestras de cada lado se juntan, así que una máquina que se acelera o se
  frena pesa en los dos. Es la comparación para un gate de CI, que no depende
  de dónde se midió antes. Un benchmark que la revisión no tiene es nuevo.
- `--compiler <tondo|revision>` compara con lo que otro `tondo` mide de los
  mismos tests: un ejecutable, o una revisión del repositorio de tondo, que
  construye una vez (7.19 del toolchain). Ese `tondo` los ejecuta como se
  pidió, con `--save-baseline` a un archivo de la caché, y estos se comparan
  con ella como con `--baseline`; el reporte la nombra `compiler`. Es la
  comparación de un cambio del compilador, con `--regression-by instructions`
  para no depender del ruido de la máquina. Bajo cada benchmark cuyas
  instrucciones se movieron medio por ciento o más, o cuyo tiempo cambió
  donde el procesador no las cuenta, nombra las funciones que
  su test alcanza cuyo código el otro `tondo` hace distinto: del programa,
  instancias de `std` y de las dependencias, la glue por su tipo y las
  entradas del runtime, con sus instrucciones antes y ahora, las que más
  cambiaron primero, como las da `tondo asm --compiler`; o dice que ninguna
  cambió, y entonces lo que se movió es dónde está su código o lo que lee. El
  reporte las da en `code_changed`.
- Con `--compiler` o `--against`, `--baseline <ruta>` compara además con una
  línea base guardada, como la de la última tabla frente a Go
  (`bench/baselines/table.json`). Cada benchmark dice en su línea cuánto
  cambiaron sus instrucciones desde ella, como `+2.4% ins since table`, con
  el nombre del archivo sin `.json`. Con `--regression-by instructions`,
  `--max-regression` falla también por un benchmark que la supera desde la
  línea base, aunque ningún cambio la supere por sí solo. Una línea base
  medida en otro procesador, sistema o arquitectura no se compara: el
  reporte lo dice una vez, con dónde se midió cada lado. En el reporte,
  cada benchmark la lleva en `since`.

Con una línea base, cada benchmark dice cuánto cambió la mediana, el intervalo
en que está ese cambio con un 95% de confianza (de mil remuestreos con
repetición de las muestras de cada lado, con una semilla fija) y su veredicto:
`slower` si todo el intervalo es mayor que cero y el cambio pasa del 2%,
`faster` si todo es menor y el cambio baja del −2%, y `same` en otro caso; y
cuánto cambiaron sus instrucciones por ejecución, si los dos lados las
contaron, y los ciclos y los fallos que se movieron un 5% o más, de un evento
que pasa al menos una vez cada mil instrucciones:

~~~text
  collatz 10000   1.137 ms/op  ±1.5%  0 allocs/op  0 B/op  7.43M ins/op  +25.8% slower, +0.0% ins, cycles +23.6%, branch misses +41.2%
~~~

`--max-regression <percent>` hace fallar la invocación (9.6) si un benchmark
es `slower` en más de ese porcentaje, o si sus asignaciones o sus bytes por
ejecución, que son exactos, crecen más que ese porcentaje y además en una
asignación por cada cien ejecuciones, o en ocho bytes por ejecución, como
mínimo: lo que asignan unas pocas ejecuciones de cada mil, como un thread de C
que empieza, no es del código, y una cuenta así cambia de una medida a otra.
La salida para personas añade el cambio, y el de las instrucciones, a la línea
de cada benchmark, con sus asignaciones y bytes de antes cuando cambiaron,
falle o no, y lista al final los que empeoraron:

~~~text
test app::unit::app::fibonacci ... ok
  fib 20     65.05 µs/op  ±0.5%  0 allocs/op  0 B/op  566.2k ins/op  +79.2% slower, +79.1% ins, REGRESSED

benchmarks that regressed beyond 5%:
  app::unit::app::fibonacci fib 20: 79.2% slower
~~~

`--regression-by instructions` juzga con `--max-regression` las instrucciones
por ejecución en lugar del tiempo: un benchmark empeora si sus instrucciones,
sus asignaciones o sus bytes crecen más que ese porcentaje, y el tiempo se
sigue diciendo sin hacer fallar nada. Es el juicio de un cambio del compilador
o de un gate en máquinas compartidas, donde el tiempo se mueve con dónde cae
el código o con lo que corre al lado. Un benchmark cuyas instrucciones no
contó uno de los lados empeora con esa razón. `--regression-by time`, el
valor por defecto, juzga el tiempo.

`--layouts <n>`, de 2 a 16, compila además los tests con sus funciones, las
del runtime y los datos de este, en otros `n - 1` órdenes y mide cada
benchmark también en cada uno, con `--bench-time` cada vez: el tiempo de un
benchmark se mueve hasta un tercio solo con dónde caen su código y sus
datos. Sus medidas siguen siendo las del orden de
siempre, y la línea para personas añade el rango de las medianas de los
órdenes; el reporte las da en `layouts_ns_per_op`, la de siempre primero.
Comparado con una línea base que también se midió en varios órdenes, un
benchmark es `slower` solo si su mediana en cada orden pasa de la de todos
los de la línea base en más del 2%, `faster` si queda por debajo de todas en
más del 2%, y `same` en otro caso: un cambio que el orden explica no es del
cambio. Con `--compiler`, el otro `tondo` mide también en `n` órdenes y cada
benchmark se juzga así entre los dos, en una sola ejecución. No admite
`--against`, que mide los tests de otra revisión con este `tondo`.

~~~text
  collatz 10000   879.1 µs/op  ±0.5%  0 allocs/op  0 B/op  7.43M ins/op  3 layouts 879.1 µs–1.126 ms
~~~

`--series <base>..<head>` mide los benchmarks con el `tondo` de cada
revisión de base a head, por los primeros padres de head, que cambia lo que
lee una construcción release de tondo: sus fuentes y lo que embeben, sus
dependencias y su toolchain, no sus tests. Un commit que no lo cambia es el
`tondo` de su padre, y lo dice sin construirlo ni medirlo. Cada `tondo` lo
construye `tondo compiler` (7.19 del toolchain), que solo toma uno con el
registro de su construcción; si uno no se construye, no se mide nada, y dos
revisiones seguidas que dan los mismos bytes se miden una vez. Todos miden
las mismas fuentes, los proyectos tal como están donde se ejecuta. Primero
ejecuta un benchmark de cada proyecto con cada `tondo`, y no mide nada más
si uno falla. Mide cada revisión una vez y guarda la medida bajo el sha256
de su `tondo`, el de las fuentes medidas, las opciones que cambian la
medida, las variables `TONDO_*` del entorno y cuántas variables tiene, que
dice al empezar, pues de ellas depende lo que cuesta arrancar un programa, y
la máquina: el procesador, la versión del kernel y la de la biblioteca de C;
otra serie con lo mismo la toma de la caché y dice desde cuándo, y `--fresh`
lo mide todo otra vez. Una medida con tests fallidos no se guarda: sirve a
esa serie, y la siguiente mide esa revisión otra vez. De cada commit dice
los benchmarks que movió frente al anterior, por sus instrucciones, en medio
por ciento o más, y por sus asignaciones y sus bytes por ejecución, que son
exactos, con sus dos tiempos sin veredicto, pues una ejecución de cada lado
dice poco del tiempo; y el tamaño del ejecutable de los tests de cada
proyecto, donde corren sus benchmarks, cuando cambió. Luego mide head frente
a base por turnos, como `--compiler`, con `--layouts`, `--max-regression`,
`--regression-by` y `--baseline`, que solo toma esa comparación, y atribuye
cada benchmark que empeoró al commit cuyo paso más hizo crecer lo que
empeoró: sus asignaciones, sus bytes o sus instrucciones, que juzgan también
el tiempo; o dice que ninguno lo hizo y que lo movió dónde cae su código. Un
benchmark cuyo test falla con una revisión no tiene medida allí: la serie
sigue, los pasos de cada lado lo dicen y la invocación falla al final
nombrando el test y la revisión. Cada resultado nombra las revisiones y los
sha256 que compara; con `--json` da `tondo-series-0.1/1`. No admite
`--compiler`, `--against`, `--save-baseline`, `--report` ni `--watch`.

### 10.5 Perfiles

`--profile cpu` escribe un perfil de cada test, y con `--bench` de cada
benchmark, en el formato de pprof de 7.15 de la especificación del toolchain:
las muestras de cada milisegundo de procesador mientras el test corre, o
mientras el benchmark toma sus muestras, sin el calentamiento ni la tanda que
cuenta. `--profile instructions`, en Linux, toma las muestras por las
instrucciones que corren, como `tondo profile --instructions`, y no por el
tiempo. `--profile memory` cuenta en su lugar lo que asignan, como lo cuenta
`tondo profile --memory`, lo que hace más lenta cada asignación: un
benchmark medido así no se compara con uno medido sin él. Cada perfil va a
`target/profiles/<id>.<cpu|instructions|memory>.pprof` del proyecto, con `::`
del id como `.`, o `<id>--<benchmark>.<cpu|instructions|memory>.pprof`, con los caracteres que no son
letras, dígitos, `.`, `_` ni `-` como `_`. Un test demasiado corto para tener
una muestra no tiene perfil. La salida para personas lista los perfiles al
final, y el reporte, en `profiles` (15.1).

### 10.6 Fuzzing

Un test que hace fuzzing llama a `testing.fuzz(name, seeds, body)` en su
propio cuerpo, como un benchmark llama a `testing.bench` (10.4): el análisis
lo sabe sin ejecutar nada y la lista (15.4) lo marca con `fuzz`.
`testing.fuzz` en cualquier otro lugar es `E2007`.

~~~tondo
test parsesAnyDocument {
    testing.fuzz("parse", ["{{}}", "[1, 2]", "\"x\""], (text: String) {
        match json.parse(text) {
            ok(value) => assert(json.parse(json.encode(value).expect("valid JSON value")) == ok(value)),
            err(_) => {}
        }
    })?
}
~~~

La entrada es un valor de cualquier tipo `T` con `serialization.Encode` y
`serialization.Decode`, que el compilador implementa para cada record, enum y
newtype cuyas partes los tienen (14.7 de la librería estándar): un `String`,
un `Array[Byte]` o un `Request { method, path, headers }`. Las semillas son
valores de ese tipo, escritos en el código. Una entrada falla cuando el cuerpo
falla: un `assert` o un pánico terminan el test, como siempre, y un `err`
termina la llamada, que devuelve ese error. Lo que el código debe rechazar se
trata en el cuerpo.

Cada entrada se guarda como el JSON que `json.encode` escribe para ella. Las
que fallaron están en el fuzz store del paquete (15.14), junto a su test:

~~~text
fuzz/<kind>/<module>/<suites...>/<test>/<name>/<hash>.json
~~~

Sin `--fuzz`, `testing.fuzz` ejecuta el cuerpo con cada semilla, en orden, y
después con cada entrada del store de esa llamada, en el orden de sus nombres:
una entrada que falló una vez es un test de regresión para siempre, sin nada
aleatorio. Una entrada del store que ya no se lee como `T` es `P2011`, que
nombra el archivo: se corrige o se borra.

`--fuzz` ejecuta solo los tests de la selección que hacen fuzzing. Cada llamada
a `testing.fuzz` repite primero lo de sin `--fuzz`, y si pasa busca entradas
que fallen:

1. El build de tests cuenta lo que se ejecuta como `--coverage` (10.3), del
   código del proyecto, de sus dependencias y de la stdlib, salvo el bucle de
   `testing.fuzz`, y no el de los tests, y registra los
   operandos de cada comparación de enteros o de textos de ese código
   (`==`, `!=`, `<`, `<=`, `>`, `>=` y los patrones literales de `match`).
2. Parte de las semillas, del store y del corpus (más abajo), o de valores
   generados si no hay ninguno. Cada entrada nueva sale de una anterior por
   una mutación que conoce la forma de `T`: un número cambia de valor, también
   a los de frontera (0, −1, los extremos; JSON no tiene NaN ni infinitos); un texto cambia por bytes sin
   dejar de ser UTF-8 válido; una lista pierde, repite o intercambia
   elementos; un opcional pasa a `none` o a un valor; un enum cambia de
   variante; una parte se cambia por la de otra entrada. Toma valores de los
   textos y enteros literales del código y de los operandos de sus
   comparaciones.
3. Cuenta en cada entrada lo que se ejecutó. Una entrada que lleva algún
   contador a un tramo que ninguna anterior alcanzó (1, 2, 3, de 4 a 7, de 8
   a 15, de 16 a 31, de 32 a 127, 128 o más) entra en el corpus.
4. Una entrada que falla termina la búsqueda de esa llamada. El runner la
   reduce mientras siga fallando igual, con el mismo estado, código y lugar:
   quita elementos y campos opcionales, acorta textos y acerca números a 0. La
   reducida va al store, y el test falla con ella. La reducción dura como
   mucho 30 segundos; si terminan antes de llegar a la entrada más simple, el
   informe lo dice y guarda la más simple alcanzada.

Una entrada falla también si tarda más de `--fuzz-timeout` segundos, 1 por
defecto (`timeout`), cuando vuelve a tardarlo ejecutada sola en un trabajador
nuevo: una máquina ocupada puede detener un proceso ese tiempo, y una entrada
que entonces termina a tiempo no falla, el informe la cuenta aparte y la
búsqueda sigue con el tiempo que le queda; lo mismo al reducirla. Falla
también si la memoria viva del trabajador pasa de `--fuzz-memory` MiB, 2048
por defecto (`resource-limit`); un trabajador que muere en una entrada falla
con ella (`crashed`). Un trabajador ejecuta las
entradas una tras otra, sin empezar otro proceso.

La búsqueda sigue hasta Ctrl-C, hasta que pasan `--fuzz-time` segundos o hasta
que cada llamada falla. Ctrl-C la termina sin interrumpir la invocación: el
reporte se escribe. Los trabajadores (`--jobs`) se reparten las llamadas; dos
de la misma llamada comparten lo que encuentran. El corpus de cada llamada,
las entradas que alcanzaron algo nuevo, se guarda en `target/fuzz/` del
proyecto, con la forma del store, y la siguiente búsqueda empieza por él;
`--fuzz-corpus <dir>` lo guarda en ese directorio, que varias máquinas o
ejecuciones de CI pueden compartir. `--fuzz` no admite `--bench`, `--coverage`
ni un reporte de cobertura, `--retry`, `--repeat`, `--schedules`, `--watch`
ni `--update-snapshots`.

En una terminal, la salida para personas da una línea por llamada que cambia
mientras busca, y fuera de una terminal una cada 10 segundos:

~~~text
fuzzing 2 tests on 16 workers until Ctrl-C (--fuzz-time sets a limit)
  parsesAnyDocument › parse     0:42  1.7M inputs  41k/s  corpus 312  coverage 87%  new 3s ago
  decodesRequests › decode      0:42  0.9M inputs  22k/s  corpus 120  coverage 64%  new 11s ago
~~~

Un fallo dice qué falló, con la entrada reducida, dónde quedó y cómo
reproducirlo:

~~~text
FAILED parsesAnyDocument › parse after 0:12 (480k inputs)
  index 3 is out of bounds at src/parse.to:41:12
  input, reduced from 214 to 4 bytes:
    "[[\u0000"
  saved in fuzz/unit/app/parsesAnyDocument/parse/3f2a9c4e81d07b55.json, which `tondo test` runs from now on
  reproduce: tondo test --exact app::unit::app::parsesAnyDocument
  debug:     tondo debug --test app::unit::app::parsesAnyDocument
~~~

Al terminar, cada test dice por llamada cuántas entradas probó, en cuánto
tiempo, su corpus y su cobertura. El reporte (15.1) da lo mismo en `fuzz`
de cada intento, y los eventos (15.9) el progreso de cada llamada.

## 11. Frontera con `assert` y `std.testing`

### 11.1 Núcleo suficiente

Un programa puede escribir tests útiles usando solo lenguaje y prelude:

~~~tondo
test addsValues {
    let value = 20 + 22
    assert(value == 42, "expected 42")
}
~~~

`assert` sigue disponible fuera de tests y nunca se elimina de builds
optimizados.

### 11.2 Núcleo sellado y responsabilidad de `std.testing`

El control, la metadata, la evidencia y el dominio temporal mínimos del runner
forman parte de esta especificación. Sus firmas exactas son:

~~~tondo
pub fn log(message: String)
pub fn tags(values: Map[String, String])
pub fn failNow(message: String): Never
pub fn skip(reason: String): Never
pub fn attach(name: String, mediaType: String, data: Array[Byte])
pub fn snapshot[T: serialization.Encode](
    name: String,
    value: T,
    ignore: Array[String] = [],
    matches: Map[String, String] = [:],
    replace: Map[String, String] = [:],
)

pub fn withVirtualTime[
    E,
    F: Send + CallOnce[fn(VirtualTime): Unit ! E],
](body: F): ! E

pub fn VirtualTime.settle(self)
pub fn VirtualTime.advance(self, duration: time.Duration)

pub fn bench[T, E, F: CallMut[fn(): T ! E]](name: String, body: F): ! E
pub fn keep[T](value: T)
pub fn fuzz[
    T: serialization.Encode + serialization.Decode,
    E,
    F: CallMut[fn(T): Unit ! E],
](name: String, seeds: Array[T], body: F): ! E
~~~

Se utilizan mediante resolución de módulo ordinaria:

~~~tondo
import std.testing

fn connectService(): Client ! ConnectError {
    testing.log("connecting to integration service")
    Client.connect()
}

test importsUsers {
    testing.tags([
        "component": "users",
        "kind": "integration",
    ])

    if not serviceAvailable() {
        testing.skip("requires the integration service")
    }

    let client = connectService()?
    let imported = client.importUsers()?

    if imported != 42 {
        testing.failNow("expected 42 users, found {imported}")
    }
}
~~~

Las operaciones de control, metadata y evidencia son monomórficas salvo
`snapshot`. `log`, `failNow` y `skip` reciben un solo `String`; interpolación y
formatting ocurren antes de la llamada. `tags` recibe exactamente un
`Map[String, String]`. `attach` recibe un `Array[Byte]` ya materializado.
`snapshot` es genérica sobre el valor que compara: un `String`, o cualquier
valor con `serialization.Encode`, que `import std.testing` trae consigo. No existen
niveles de log, timestamps, un tipo dinámico de metadata, reflection de valores
ni sobrecargas variádicas en Tondo 0.1.

`withVirtualTime` es genérica únicamente sobre la unión de error y el tipo
concreto del cierre. Exige `CallOnce` porque ejecuta el body una vez y `Send`
porque su tarea puede cambiar de thread. Un body infallible infiere `E = Never`; uno
fallible conserva exactamente `E`. La llamada usa el `?` ordinario para
propagar ese canal; con `E = Never` no existe rama `err` ejecutable. No existe
type erasure, allocation de callback ni wrapper `Task`.

`bench` recibe una closure escrita en la llamada. Es genérica sobre lo que da
el cuerpo, su error y el tipo concreto de la closure, y exige `CallMut` porque
ejecuta el cuerpo muchas veces. Como `withVirtualTime`, infiere el error del
cuerpo, `Never` si no falla, y la llamada lo propaga con el `?` ordinario.
`keep` recibe cualquier valor y lo da por usado: el optimizador no puede
eliminar lo que lo calculó. `fuzz` recibe también una closure escrita en la
llamada, que ejecuta con cada entrada, así que exige `CallMut`; es genérica
sobre la entrada, que se escribe y se lee como JSON, el error del cuerpo y el
tipo de la closure.

`VirtualTime` es un tipo opaco test-only con `Copy`, `Send` y `Share`, sin
`Equatable`, `Key` ni `Display`. El usuario nunca lo construye:
`withVirtualTime` se lo da al cierre, y deja de mover el reloj al terminar. `settle` y `advance` esperan, porque conducir otras tareas es una
espera visible.

Estas operaciones son intrínsecas y selladas dentro de un artefacto de test:

- `log` devuelve `Unit` y añade un elemento al buffer del nodo activo.
- `tags` devuelve `Unit` y fusiona metadata conforme a 9.4.
- `failNow` produce `P0007` y tiene resultado `Never`.
- `skip` exige una razón, produce el terminal cooperativo de skip y tiene
  resultado `Never`.
- `attach` copia un artifact conforme a 9.7 o produce `P2006`; devuelve `Unit`.
- `snapshot` compara o actualiza un archivo del store conforme a 9.7, produce
  `P2007`/`P2008` cuando corresponde y devuelve `Unit`.
- `withVirtualTime` crea y desmonta el dominio de 7.9 y propaga retorno, error,
  pánico, skip y cancelación de la closure sin reinterpretarlos.
- `VirtualTime.settle` observa quiescencia sin mover el reloj y
  `VirtualTime.advance` conduce el dominio hasta un target exacto.
- `bench` ejecuta su cuerpo una vez, o lo mide conforme a 10.4 con `--bench`;
  produce `P2009` si su nombre está vacío, tiene un carácter de control o ya
  nombra otro benchmark del mismo test, y devuelve el error del cuerpo.
- `keep` devuelve `Unit`.
- `fuzz` ejecuta su cuerpo con cada semilla y cada entrada guardada, o busca
  entradas que fallen conforme a 10.6 con `--fuzz`; produce `P2010` si su
  nombre está vacío, tiene un carácter de control o ya nombra otra llamada
  del mismo test, y `P2011` si una entrada guardada no se lee como su tipo; y
  devuelve el error del cuerpo.
- Llamadas desde helpers, closures o tasks estructuradas conservan el envelope
  de la entrada que las alcanzó; `bench` y `fuzz` solo se admiten en el cuerpo
  de un test (`E2006`, `E2007`).
- Ninguna expone ID, nombre, path, estado, runner ni referencia a otro nodo.
- No existe `TestContext`, `currentTest()`, registro runtime ni callback de
  lifecycle.

El resto de `std.testing` es librería ordinaria y su especificación estándar
debe considerar como mínimo:

- Igualdad con impresión de actual y esperado.
- Comparación de texto con diff.
- Comparación aproximada de floats con tolerancia explícita.
- Comprobaciones sobre `Option` y `Result` sin ocultar su consumo.
- Workspace o directorio temporal con cleanup terminal explícito.
- Captura o inspección portable de output cuando el target lo permita.
- Formatting y diffs ricos sobre el `snapshot` textual ya fijado, sin crear otro
  store ni otra política de actualización.
- Datos generados con seed, shrinking, replay y seguridad reproducibles.

El protocolo `Shrink` de los datos generados está sellado en Tondo 0.1. El
compilador proporciona `Shrink.candidates` únicamente para escalares numéricos,
`String` y `Array[T]` cuando sus elementos tienen la misma capacidad; un
programa no puede declarar `impl Shrink` y recibe `E1114` si lo intenta. Esta
decisión mantiene el orden, los límites y la atomicidad del shrinking
deterministas en todos los backends. Los tipos nominales pueden participar
envolviendo una forma intrínseca o exponiendo explícitamente sus datos para
los casos de test, pero no pueden añadir dispatch de shrinking al prelude.

Sus funciones pueden terminar mediante `assert`/pánico o devolver un error
documentado. No reciben acceso reflectivo a valores privados ni pueden registrar
suites o tests en runtime. La especificación estándar puede añadir helpers, pero
no cambiar estas firmas, sus terminales, merge de tags, dominio temporal ni el
envelope fijados aquí.

### 11.3 Setup y teardown

Setup reutilizable por cada test es una función normal y se invoca
explícitamente:

~~~tondo
fn configuredStore(): Store ! StoreError {
    Store.open(testConfiguration())?
}

test readsExistingValue {
    let store = configuredStore()?
    defer Store.close(store)

    assert(store.read("name")? == "Ada")
}
~~~

Teardown por test utiliza `defer`. No existen `beforeEach`, `afterEach` ni orden
implícito de fixtures.

Cuando una inicialización costosa debe ejecutarse una vez para varias hojas se
utiliza una suite:

~~~tondo
suite persistentStore {
    let service = StoreService.start()?
    let endpoint: String = service.endpoint()
    defer StoreService.stop(service)

    test readsWrittenValue {
        let store = Store.connect(endpoint)?
        defer Store.close(store)

        store.write("persistentStore.readsWrittenValue", "Ada")?
        assert(store.read("persistentStore.readsWrittenValue")? == "Ada")
    }

    test writesNewValue {
        let store = Store.connect(endpoint)?
        defer Store.close(store)

        store.write("persistentStore.writesNewValue", "Grace")?
        assert(store.read("persistentStore.writesNewValue")? == "Grace")
    }
}
~~~

El setup de `persistentStore` y su `defer` forman el equivalente explícito de
`beforeAll`/`afterAll`, pero su orden es léxico, existe un solo scope propietario
y no hay callbacks heredados. Cada test continúa construyendo y cerrando su
estado particular. Una suite no ejecutada por el selector tampoco ejecuta setup.

### 11.4 Tests parametrizados

Los tests tabulares utilizan colecciones, tuplas y el único `for`:

~~~tondo
test dividesIntegers {
    let cases = [
        (6, 2, 3),
        (20, 5, 4),
        (-10, 2, -5),
    ]

    for (left, right, expected) in cases {
        assert(left / right == expected)
    }
}
~~~

No existe otra sintaxis de parameterized tests. Una librería puede mejorar el
mensaje de cada fila, pero el registro contiene una sola entrada
`dividesIntegers`. Un `for` no registra subtests dinámicos y sus valores no
pueden cambiar la identidad estática del árbol.

### 11.5 Fakes y mocks

Un fake se construye con records, enums, funciones y traits estáticos. El
lenguaje no genera mocks por reflection, no intercepta métodos y no altera
visibilidad.

Un generador externo puede producir fuente de test ordinaria si declara inputs y
outputs en el build. Esa fuente se comprueba igual y no recibe privilegios
adicionales.

## 12. Patrones de uso

### 12.1 Error esperado

~~~tondo
test rejectsEmptyName {
    match parseName("") {
        ok(_) => panic("expected EmptyName, found success")
        err(NameError.EmptyName) => ()
        err(_) => panic("expected EmptyName, found another error")
    }
}
~~~

El error esperado se consume dentro del test. Permitir que escape significaría
fallo.

### 12.2 Privacidad unitaria

Archivo `src/tokenizer.to`:

~~~tondo
fn scanDigits(source: String): Int {
    source.length()
}
~~~

Archivo `src/tokenizer_test.to`:

~~~tondo
test scansAllDigits {
    assert(scanDigits("1234") == 4)
}
~~~

El companion comparte el módulo y puede llamar a `scanDigits`.

### 12.3 Frontera de integración

Archivo `tests/public_api.to`:

~~~tondo
import application.api

test createsUserThroughPublicApi {
    let user = api.createUser("Ada")?
    assert(user.name == "Ada")
}
~~~

El test solo ve símbolos `pub` de `application.api`.

### 12.4 Cleanup tras pánico

~~~tondo
test releasesResourceOnFailure {
    let resource = Resource.acquire()?
    defer Resource.release(resource)

    assert(false, "intentional failure")
}
~~~

El runner registra `failed-panic` solo después de ejecutar el `defer`.

### 12.5 Servicio de integración compartido

Archivo `tests/users.to`:

~~~tondo
import application.client

suite userApi {
    let service = TestApplication.start()?
    let endpoint: String = service.endpoint()
    defer TestApplication.stop(service)

    test createsUser {
        let api = client.connect(endpoint)?
        defer client.close(api)

        let user = api.createUser("create-user@example.test")?
        assert(user.email == "create-user@example.test")
    }

    suite validation {
        test rejectsEmptyEmail {
            let api = client.connect(endpoint)?
            defer client.close(api)

            match api.createUser("") {
                err(ApiError.EmptyEmail) => ()
                ok(_) => panic("expected EmptyEmail")
                err(_) => panic("expected EmptyEmail, found another error")
            }
        }
    }
}
~~~

Seleccionar `...::userApi::validation::rejectsEmptyEmail` ejecuta únicamente los
setups de `userApi` y `validation`, esa hoja y los teardowns correspondientes.
No ejecuta `createsUser`.

### 12.6 Skip de una suite con razón observable

~~~tondo
import std.testing

suite externalSearch {
    if not searchServiceAvailable() {
        testing.log("search service probe did not succeed")
        testing.skip("requires the external search service")
    }

    let endpoint: String = searchServiceEndpoint()

    test findsExactTitle {
        assert(search(endpoint, "Tondo")?.length() == 1)
    }
}
~~~

Si el servicio no está disponible, `externalSearch` conserva ambos mensajes,
queda `skipped` y `findsExactTitle` queda `blocked-skip`. El modo normal no lo
convierte en fallo; `tondo test --deny-skips` termina con exit `1` conservando
los mismos estados.

### 12.7 Metadata operacional

~~~tondo
import std.testing

fn identifyPaymentsScenario() {
    testing.tags([
        "component": "payments",
        "kind": "integration",
        "priority": "critical",
    ])
}

test capturesPayment {
    identifyPaymentsScenario()
    testing.log("capturing authorized payment")

    assert(capturePayment()?.status == PaymentStatus.Captured)
}
~~~

Los tres tags pertenecen únicamente a `capturesPayment`. El helper no conoce su
ID ni recibe contexto; el envelope atribuye la llamada. CODEOWNERS se resuelve
por separado desde el path del archivo y no puede ser reemplazado por un tag
`owner`.

### 12.8 Backoff sin espera real

~~~tondo
import std.testing

test retriesAfterBackoff {
    let delay = retryDelay()
    let probe = RetryProbe.new()

    testing.withVirtualTime((clock) {
        let result = spawn fetchWithRetry(probe, delay)

        clock.settle()
        assert(probe.attemptCount() == 1)

        clock.advance(delay)
        assert(result.wait() == expectedResponse())
        assert(probe.attemptCount() == 2)
    })?
}
~~~

`settle` demuestra que el primer intento terminó y el segundo permanece detrás
del timer sin elegir una pausa real aproximada. `advance` cruza exactamente el
deadline y el `wait()` final usa la misma implementación de backoff que
producción. `RetryProbe` es un double ordinario y seguro para concurrencia; no
forma parte del runner.

### 12.9 Fixture con cleanup asíncrono

~~~tondo
suite messageBroker {
    let broker = Broker.start()?
    let endpoint: String = broker.endpoint()
    defer Broker.stop(broker)

    test publishesMessage {
        assert(publish(endpoint, "ready")?.accepted)
    }
}
~~~

`Broker.stop` es una llamada infallible que espera y que consume el owner. El runner no
ejecuta un callback oculto: al abandonar la suite alcanza el `defer`
general, lo espera bajo el timeout de teardown y solo después finaliza el
envelope.

### 12.10 Artifact y snapshot

~~~tondo
import std.testing

test rendersInvoice {
    let invoice = renderInvoice(sampleInvoice())?

    testing.attach(
        "invoice-html",
        "text/html",
        invoice.bytes(),
    )
    testing.snapshot("invoice-text", invoice.plainText())
}
~~~

El attachment conserva los bytes para inspección sin convertirlos en parte del
failure. El snapshot compara texto exacto, guardado en
`snapshots/unit/invoice/rendersInvoice/invoice-text.snap`, y falla bajo
ejecución ordinaria si falta o cambia. Actualizarlo exige una invocación
explícita:

~~~text
tondo test --exact application::unit::invoice::rendersInvoice \
    --update-snapshots
~~~

La actualización no borra snapshots no alcanzados ni puede combinarse con
retry, repeat, shard o ejecución paralela.

## 13. Características deliberadamente ausentes

El contrato inicial no incluye:

- Clases base de test.
- Decorators, annotations o atributos.
- Macros de assertions.
- Descubrimiento por reflection o prefijo de función.
- Registro de tests en runtime.
- Tests o suites con nombres calculados o creados dentro de control de flujo.
- Subtests dinámicos registrados desde un `for` o callback.
- Hooks `beforeAll`, `afterAll`, `beforeEach` o `afterEach`.
- Orden declarado en fuente o dependencias entre tests.
- Estado mutable compartido de suite.
- Tags declarativos o filtrado por tags runtime.
- Selectores regex, character classes o dialectos glob dependientes del host.
- Ignorados, disabled tests o expected failures estáticos dentro de fuente.
- Skip sin razón explícita.
- Retries implícitos, históricos, dirigidos por tags o configurados mediante
  annotations por test.
- Labels estáticos de flaky y delay, backoff o jitter entre retries.
- Repetición implícita, concurrente entre iteraciones o configurada por
  annotations de fuente.
- Tiempo virtual implícito para todos los tests, un flag global que cambie su
  semántica o una keyword/modificador temporal de `test`.
- Virtualización automática de calendario civil, filesystem, red, procesos o
  callbacks externos.
- Fail-fast global que abandone hojas seleccionadas.
- Un modo que elimine `assert`.
- Una keyword separada para benchmarks.
- Una keyword separada para property tests.
- Captura recuperable de pánicos dentro del mismo runtime.
- Upload automático de attachments, inclusión Base64 en reportes o acceso de un
  attachment a un path no declarado.
- Actualización, borrado de snapshots obsoletos o aceptación de cambios sin
  `--update-snapshots`.
- Redacción automática de secretos después de que el programa los haya copiado
  a un canal observable.
- Reporte JSON/JUnit parcial presentado como completo después de interrupción.
- Hooks de teardown exclusivos de testing; se reutiliza `defer`.

Estas ausencias no impiden que `std.testing` o tooling posterior añadan
utilidades explícitas. Cualquier operación que espere un pánico debe conservar
el principio de que los pánicos no son excepciones recuperables; por ejemplo,
puede ejecutar una closure en una frontera de runtime aislada y reportar el
resultado sin exponer un `catch`.

Benchmarks, coverage, fuzzing, mutation testing y property testing son modos de
tooling construidos sobre fuentes y artefactos explícitos. No cambian la
semántica de `test`: un benchmark (10.4) y un test que hace fuzzing (10.6) son
tests que llaman a `testing.bench` y a `testing.fuzz`.

## 14. Diagnósticos nuevos

Tondo 0.1 incluye estos códigos en su registro normativo:

| Código | Nombre estable | Condición primaria |
|---|---|---|
| `E2001` | `test-node-outside-test-source` | Una declaración `suite` o `test` aparece en una fuente `production`, script o forma no clasificada como test. |
| `E2002` | `duplicate-test-node` | Dos miembros suite/test producen la misma identidad o nombre de hermano dentro del mismo árbol. |
| `E2003` | `invalid-test-source-declaration` | Una fuente de test intenta exportar API, alterar la unidad de producción sellada o ser consumida desde producción; o producción intenta importar `std.testing`. |
| `E2004` | `empty-test-suite` | Una suite no contiene ningún miembro directo y, por tanto, ningún test descendiente. |
| `E2005` | `invalid-suite-capture` | Un descendiente intenta capturar `var`, préstamo, valor afín o un tipo que no cumple `Copy + Send + Share`. |
| `E2006` | `bench-outside-test-body` | `testing.bench` aparece fuera del cuerpo de un test: en una función, una closure, un `defer` o el setup de una suite. |
| `E2007` | `fuzz-outside-test-body` | `testing.fuzz` aparece fuera del cuerpo de un test: en una función, una closure, un `defer` o el setup de una suite. |

El runtime de test añade nueve pánicos:

| Código | Nombre estable | Condición primaria |
|---|---|---|
| `P2001` | `test-skip-during-cleanup` | `testing.skip` intenta omitir un nodo mientras ejecuta `defer`, unwind o teardown. |
| `P2002` | `test-tag-conflict` | `testing.tags` intenta asociar una key ya registrada a un valor distinto dentro del mismo envelope. |
| `P2003` | `test-virtual-time-deadlock` | La raíz del dominio espera, todas sus tasks están terminadas o bloqueadas de forma durable y no existe timer ni evento interno capaz de progresar. |
| `P2004` | `overlapping-test-virtual-time` | `withVirtualTime` intenta crear un segundo dominio mientras el mismo envelope ya mantiene otro activo, por nesting o concurrencia hermana. |
| `P2005` | `test-virtual-time-range` | Un avance recibe una duración negativa o un avance explícito/automático excedería el rango representable del reloj virtual. |
| `P2006` | `test-artifact-conflict` | Un attachment tiene nombre/media type inválido o repite un nombre ya registrado en el mismo intento. |
| `P2007` | `test-snapshot-mismatch` | Un snapshot esperado no existe o sus bytes difieren del `String` actual fuera de update mode. |
| `P2008` | `test-snapshot-conflict` | Un snapshot tiene nombre inválido o repite una key ya comprobada en el mismo intento. |
| `P2009` | `test-bench-conflict` | Un benchmark tiene un nombre vacío o con un carácter de control, o repite el nombre de otro benchmark del mismo test. |
| `P2010` | `test-fuzz-conflict` | Una llamada a `testing.fuzz` tiene un nombre vacío o con un carácter de control, o repite el nombre de otra del mismo test. |
| `P2011` | `test-fuzz-input-invalid` | Una entrada del fuzz store no es JSON o no se lee como el tipo de la llamada que la ejecuta. |

`testing.failNow` reutiliza `P0007`; no añade otro código.

El resto reutiliza diagnósticos existentes:

- Sintaxis de suite/test inválida: `E0004`.
- `test` o `suite` usado como identificador reservado: `E1005`.
- Colisión de helpers ordinarios: `E1002`.
- Identidad `_` u otra declaración semánticamente mal formada: `E1115`.
- Tipo final distinto de `Unit`: `E1102`.
- Transferencia de control inválida, incluido `return` desde setup: `E1205`.
- Error o `?` incompatible: `E1301`/`E1302`.
- Ownership, préstamos y cleanup: familia `E14xx`.
- Async y concurrencia: familia `E16xx`.
- Unsafe: familia `E17xx`.

Selector vacío, glob inválido, CODEOWNERS inválido, opciones de
retry/repeat/shard/order/report/artifacts/snapshot, interrupción, timeout e
infraestructura son diagnósticos del toolchain, no nuevos errores de compilación
`E`. El cleanup sigue la forma general de `defer` fijada en 2.5, y las
violaciones de ownership conservan sus códigos `E14xx`.

Los órdenes de las tareas que un test no contempla se buscan con
`--schedules` (8.10); las tareas que un test deja vivas lo hacen fallar (7.1);
un crash muestra su señal y la traza que el runtime escribió.

## 15. Formato machine-readable

### 15.1 Forma canónica

Todos los valores JSON de este capítulo usan `tondo-test-json-v1`: UTF-8 sin
BOM, keys de schema en el orden mostrado, keys de mapas de usuario por bytes
UTF-8 y arrays en su orden normativo. Strings escapan `"` y `\`; usan `\b`,
`\t`, `\n`, `\f` y `\r` para esos cinco controles, `\u00xx` lowercase para los
demás scalars `U+0000..U+001F`, y emiten cualquier otro scalar como UTF-8 sin
escapar `/`. `null` y booleanos son lowercase; cada número sigue la forma
decimal cerrada de su campo. Una key requerida aparece exactamente una vez, una
key no aplicable se omite solo donde el schema lo autoriza y una key desconocida
es inválida.

Reportes, listas y manifests usan el layout compacto, sin whitespace fuera de
strings, y terminan en un único `LF`. Un fragmento compacto embebido en JUnit no
incluye ese `LF`. El snapshot store usa en cambio un archivo por snapshot
(15.7) para conservar diffs legibles. Los ejemplos JSON indentados son
presentaciones legibles de la forma, no sus bytes serializados.

`--test-format json` y `--report json=<path>` emiten un único objeto JSON UTF-8,
sin BOM ni bytes posteriores salvo `LF`. Los valores concretos siguientes son
un ejemplo; la forma, el orden y los tipos de los campos son normativos:

~~~json
{
  "format": "tondo-test-report-0.1/1",
  "edition": "0.1",
  "target": {
    "name": "x86_64-linux",
    "profile": "hosted"
  },
  "compiled": true,
  "selection": {
    "kind": "all",
    "value": null
  },
  "ownership": {
    "mode": "auto",
    "source": ".github/CODEOWNERS",
    "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
  },
  "shard": null,
  "order": {
    "mode": "canonical",
    "seed": null,
    "algorithm": "id-byte-order-v1"
  },
  "execution_plan": [
    "application::unit::math::arithmetic::addReturnsSum"
  ],
  "retry": {
    "max_additional_rounds": 0,
    "isolation": "fresh-worker-v1",
    "rounds": []
  },
  "repeat": {
    "count": 1,
    "isolation": "fresh-worker-per-iteration-v1"
  },
  "schedules": null,
  "artifact_store": {
    "format": "tondo-test-artifacts-0.1/1",
    "algorithm": "sha256-objects-v1"
  },
  "snapshot_policy": {
    "format": "tondo-snapshot-store-0.1/2",
    "mode": "check",
    "before_sha256": "3333333333333333333333333333333333333333333333333333333333333333",
    "after_sha256": "3333333333333333333333333333333333333333333333333333333333333333",
    "published": null
  },
  "policy": {
    "deny_skips": false,
    "allow_flaky": false
  },
  "limits": {
    "jobs": 1,
    "timeout_ms": 60000
  },
  "bench": null,
  "profiles": null,
  "fuzz": null,
  "suites": [
    {
      "id": "application::unit::math::arithmetic",
      "parent": null,
      "package": "application",
      "kind": "unit",
      "module": "math",
      "path": ["arithmetic"],
      "name": "arithmetic",
      "source": {
        "file": "src/math_test.to",
        "line": 1,
        "column": 7
      },
      "owners": ["@tondo/math"],
      "status": "passed",
      "decisive_attempt": 1,
      "attempts": [
        {
          "index": 1,
          "iteration": 1,
          "round": 0,
          "unit": null,
          "status": "passed",
          "phase": null,
          "blocked_by": null,
          "failure": null,
          "skip": null,
          "tags": {},
          "artifacts": [],
          "snapshots": [],
          "virtual_time": [],
          "benchmarks": [],
          "fuzz": [],
          "logs": [],
          "stdout": {"encoding": "utf8", "data": ""},
          "stderr": {"encoding": "utf8", "data": ""}
        }
      ]
    }
  ],
  "tests": [
    {
      "id": "application::unit::math::arithmetic::addReturnsSum",
      "parent": "application::unit::math::arithmetic",
      "package": "application",
      "kind": "unit",
      "module": "math",
      "path": ["arithmetic", "addReturnsSum"],
      "name": "addReturnsSum",
      "source": {
        "file": "src/math_test.to",
        "line": 2,
        "column": 10
      },
      "owners": ["@tondo/math"],
      "bench": false,
      "fuzz": false,
      "status": "passed",
      "decisive_attempt": 1,
      "attempts": [
        {
          "index": 1,
          "iteration": 1,
          "round": 0,
          "unit": null,
          "status": "passed",
          "blocked_by": null,
          "failure": null,
          "skip": null,
          "tags": {
            "component": "math",
            "kind": "unit"
          },
          "artifacts": [],
          "snapshots": [],
          "virtual_time": [],
          "benchmarks": [],
          "fuzz": [],
          "logs": [],
          "stdout": {"encoding": "utf8", "data": ""},
          "stderr": {"encoding": "utf8", "data": ""}
        }
      ]
    }
  ],
  "summary": {
    "selected": 1,
    "executed": 1,
    "passed": 1,
    "flaky_passed": 0,
    "skipped": 0,
    "blocked_setup": 0,
    "blocked_skip": 0,
    "failed_error": 0,
    "failed_panic": 0,
    "resource_limit": 0,
    "timeout": 0,
    "crashed": 0,
    "infrastructure": 0,
    "retried": 0,
    "repeated": 0,
    "test_attempts": 1,
    "suite_selected": 1,
    "suite_passed": 1,
    "suite_flaky_passed": 0,
    "suite_skipped": 0,
    "suite_blocked_setup": 0,
    "suite_blocked_skip": 0,
    "suite_failed": 0,
    "suite_retried": 0,
    "suite_repeated": 0,
    "suite_attempts": 1,
    "artifacts": 0,
    "artifact_bytes": "0",
    "snapshots": 0,
    "snapshot_matched": 0,
    "snapshot_missing": 0,
    "snapshot_mismatched": 0,
    "snapshot_created": 0,
    "snapshot_updated": 0,
    "failed": 0
  }
}
~~~

`selection.kind` es `all`, `filter`, `glob` o `exact`; `value` es `null` para
`all` y conserva el argumento exacto en los otros casos; con varios `--exact`,
es el array de sus ids en el orden en que se dieron.
`target.name` es la arquitectura y el sistema donde corrieron los tests, como
`x86_64-linux` o `aarch64-macos`, y `profile` vale `hosted`.
`policy.deny_skips` y `policy.allow_flaky` contienen los valores efectivos de
sus flags. `limits.jobs` y `limits.timeout_ms` contienen el número de
trabajadores y el timeout efectivo por entrada. `bench` es `null` sin
`--bench`, y con él dice cuánto midió cada benchmark y dónde (15.11). Cada
test dice con `bench` si es un benchmark (10.4), y cada intento da en
`benchmarks` lo que midieron los suyos, en el orden en que terminaron: vacío
sin `--bench`. `profiles` es `null` sin `--profile`, y con él da cada perfil
escrito como `{"test", "bench", "profile"}`: el id del test, el nombre del
benchmark o `null`, y la ruta del archivo desde el directorio del proyecto.
`fuzz` es `null` sin `--fuzz`, y con él da sus límites (15.15). Cada test dice
con `fuzz` si hace fuzzing (10.6), y cada intento da en `fuzz` lo que hizo
cada llamada a `testing.fuzz`, en el orden en que terminaron (15.15).

`ownership.mode` es `auto`, `explicit` o `none`. `source` y `sha256` son strings
cuando se utilizó un CODEOWNERS y `null` en otro caso. `source` siempre es
lógico y relativo a la raíz del repositorio; `sha256` contiene exactamente
sesenta y cuatro dígitos hexadecimales lowercase sobre los bytes originales.

`shard` es `null` sin partición. Con `--shard 2/8` contiene exactamente:

~~~json
{
  "index": 2,
  "count": 8,
  "algorithm": "sha256-mod-v1"
}
~~~

`order` refleja la configuración efectiva. En modo random, `seed` contiene
dieciséis dígitos hexadecimales lowercase y `algorithm` es
`sha256-tree-v1`. `execution_plan` contiene una vez cada ID de test posterior al
shard, en prioridad de dispatch; no contiene suites.

`retry.max_additional_rounds` contiene el valor efectivo de `--retry` e
`isolation` vale `fresh-worker-v1`. `rounds` describe únicamente las rondas de
retry que llegaron a ejecutarse; la ronda inicial ya está representada por
`execution_plan`. Una ronda no vacía tiene esta forma:

~~~json
{
  "round": 1,
  "units": [
    {
      "kind": "test",
      "id": "application::unit::math::arithmetic::addReturnsSum",
      "execution_plan": [
        "application::unit::math::arithmetic::addReturnsSum"
      ]
    }
  ]
}
~~~

`round` comienza en `1` y es contiguo. `kind` es `test` o `suite`; `id`
identifica la raíz causal definida por 8.7. El plan de una unidad contiene
únicamente hojas de la selección y shard originales, en su orden relativo
dentro del plan original. Las unidades siguen el orden normativo de 8.7 y no se
solapan por descendencia después de absorber causas bajo una suite exterior.
`rounds` queda vacío si no se autorizó retry o no apareció ningún candidato
elegible.

`repeat.count` contiene el valor efectivo de `--repeat`, incluido el default
`1`; `isolation` es siempre `fresh-worker-per-iteration-v1`. Count `1` no
activa la policy de campaña. Retry y repeat no pueden estar activos
simultáneamente: `repeat.count > 1` implica
`retry.max_additional_rounds == 0` y `retry.rounds == []`.

`schedules` es `null` sin `--schedules`; si no, contiene `count`, la `seed` de
la iteración `1` en dieciséis dígitos hexadecimales lowercase y `algorithm`,
siempre `pct-single-worker-v1`; la seed de cada intento se deriva de su
`iteration` según 8.10.

`artifact_store` identifica el store aunque ningún intento adjunte bytes; no
contiene el path físico seleccionado. `snapshot_policy.mode` es `check` o
`update`. `before_sha256` identifica los stores canónicos materializados antes
de ejecutar; `after_sha256` coincide en check mode y contiene el árbol
publicado en update mode. `published` es `null` en check mode; en update mode es
`true` cuando todos los stores se publicaron y `false` cuando otros resultados
impidieron aplicar los cambios, en cuyo caso `after_sha256 == before_sha256`.
Si una publicación iniciada no puede terminar de forma fiable, no existe
reporte `/1` válido que afirme un `after_sha256` completo.

`suites` contiene el bosque mínimo necesario para los tests del shard,
incluidos nodos `blocked-setup` y `blocked-skip`. `tests` contiene todas sus
hojas, se hayan ejecutado o bloqueado. Cada descriptor aparece una sola vez,
aunque tenga varios intentos. Todos los campos normativos aparecen incluso
cuando están vacíos o son `null`; `kind` es `unit` o `integration`.

`source` identifica la declaración mediante path lógico, línea y columna,
ambas desde `1`.
`owners` conserva el orden de la línea CODEOWNERS ganadora. Un descriptor nunca
mezcla owners estáticos con los `tags` runtime de sus intentos.

`parent` contiene el ID de la suite inmediata o `null` para un nodo top-level.
`path` contiene únicamente los identificadores de suite y test posteriores al
module path. En una suite termina en su propio nombre; en un test termina en el
nombre del test.

`status` es el agregado y `decisive_attempt` es un índice válido dentro de
`attempts`, ambos derivados exactamente como en 9.1. `attempts` nunca está vacío
y sus objetos se ordenan por `index`. Los índices empiezan en `1`, son contiguos
y no se reinician entre iteraciones ni rondas. `iteration` está entre `1` y
`repeat.count`. Con repeat, cada nodo produce como máximo un intento por
iteración y usa `round: 0`, `unit: null`. Sin repeat, `iteration` vale `1`;
`round` vale `0` o el número de una ronda presente en `retry.rounds`. `unit` es
`null` en ronda `0`; en otra ronda es el índice one-based de la unidad dentro de
`retry.rounds[].units`. Un nodo produce como máximo un intento por pareja
`(iteration, round, unit)`, aunque varias unidades pueden producir intentos del
mismo nodo en una misma ronda.

Cada intento de suite incluye `phase`; cada intento de test no lo incluye. La
pareja `status`/`phase` de suite pertenece al conjunto cerrado de 9.1.
`blocked_by` es `null` salvo en un intento `blocked-setup` o `blocked-skip`, en
cuyo caso contiene exactamente:

~~~json
{
  "id": "application::unit::math::arithmetic",
  "attempt": 2
}
~~~

El ID señala una suite del mismo reporte y `attempt` un índice existente de esa
suite que contiene la causa. `tags`, `artifacts`, `snapshots`, `virtual_time`,
`logs`, `warnings`, `stdout`, `stderr`, `failure` y `skip` pertenecen exclusivamente a su
intento; nunca se fusionan entre intentos. No se admiten campos de extensión sin
cambiar el identificador de formato.

Un descriptor de `artifacts` tiene exactamente:

~~~json
{
  "name": "http-response",
  "media_type": "application/json",
  "size": "128",
  "sha256": "4444444444444444444444444444444444444444444444444444444444444444",
  "object": "objects/4444444444444444444444444444444444444444444444444444444444444444"
}
~~~

`size` es decimal no negativo sin padding dentro de un string. `object` es
lógico, relativo al artifact store y derivado únicamente de `sha256`.

Un descriptor de `snapshots` tiene exactamente:

~~~json
{
  "name": "response",
  "status": "matched",
  "expected_sha256": "5555555555555555555555555555555555555555555555555555555555555555",
  "actual_sha256": "5555555555555555555555555555555555555555555555555555555555555555"
}
~~~

`status` es `matched`, `missing`, `mismatched`, `created` o `updated`.
`expected_sha256` es `null` para `missing`/`created`; en los demás casos es el
hash previo. Ambos hashes se calculan sobre los bytes UTF-8 exactos del
`String`; `actual_sha256` siempre está presente. `created` y `updated` describen
cambios stageados aunque `snapshot_policy.published` termine `false`.

`virtual_time` contiene los dominios creados durante ese intento y está vacío si
no alcanzó `withVirtualTime`. Cada dominio aparece incluso si su closure terminó
por error, pánico, skip, timeout o límite, con esta forma exacta:

~~~json
{
  "index": 1,
  "elapsed_ns": "5000000000",
  "automatic_advances": 0,
  "explicit_advances": 1,
  "settles": 0
}
~~~

`index` empieza en `1` y es contiguo por orden de creación. `elapsed_ns` es el
instante final relativo a cero expresado como entero decimal no negativo sin
padding dentro de un string; así no pierde precisión en consumidores JSON.
`automatic_advances` cuenta saltos al próximo deadline realizados por
quiescencia, `explicit_advances` llamadas a `advance` completadas y `settles`
llamadas a `settle` completadas. Visitar varios deadlines dentro de una llamada
explícita no aumenta `automatic_advances`. Un dominio interior rechazado por
`P2004` nunca fue creado y no añade descriptor.

### 15.2 Orden y estabilidad

- `suites` se ordena por `id`.
- `tests` se ordena por `id`.
- `execution_plan` sigue 8.4 y no altera el orden de los arrays anteriores.
- `retry.rounds` se ordena por `round`; sus `units` siguen 8.7 y cada
  `execution_plan` de unidad conserva el orden relativo del plan inicial.
- `attempts` se ordena por `index`; no se reordena por status ni por tiempo de
  finalización.
- `artifacts` y `snapshots` se ordenan por `name` bytewise dentro de su intento.
- `virtual_time` se ordena por `index`; sus contadores y `elapsed_ns` son
  deterministas para la misma ejecución interna.
- `owners` conserva el orden textual de su única línea ganadora.
- Las keys de cada mapa `tags` se ordenan por bytes UTF-8.
- Keys conocidas se serializan en el orden mostrado por el schema del
  toolchain.
- Cada `logs` conserva el orden observado dentro de su único envelope.
- Each `stdout` and `stderr` is an exact `{encoding, data}` stream as defined
  in 9.3; fields appear in that order, including for empty output.
- `summary.selected = execution_plan.length = tests.length`.
- `summary.selected` es la suma exacta de `passed`, `flaky_passed`, `skipped`,
  `blocked_setup`, `blocked_skip` y los seis contadores de fallo agregado de
  test.
- `summary.executed` cuenta identidades de test con al menos un intento distinto
  de `blocked-setup` y `blocked-skip`; puede solaparse con un bloqueo agregado
  posterior y no es una segunda partición de `selected`.
- `summary.retried` cuenta tests con algún intento `round > 0`;
  `summary.repeated` cuenta tests con intentos en más de una `iteration`; y
  `summary.test_attempts` es la suma de las longitudes de todos sus arrays
  `attempts`, incluidos intentos bloqueados.
- `summary.suite_selected` es la suma exacta de `suite_passed`,
  `suite_flaky_passed`, `suite_skipped`, `suite_blocked_setup`,
  `suite_blocked_skip` y `suite_failed`.
- `summary.suite_retried` cuenta suites con algún intento `round > 0`;
  `summary.suite_repeated` cuenta suites con más de una `iteration`; y
  `summary.suite_attempts` suma las longitudes de sus arrays `attempts`.
- `summary.suite_failed` cuenta suites en cualquiera de los seis estados de
  fallo ejecutado; las suites bloqueadas no vuelven a contar la causa.
- `summary.failed` es la suma de los seis contadores de fallo de test y
  `suite_failed`. `flaky_passed`, skips y hojas bloqueadas no incrementan ese
  contador; las policies pueden producir exit `1` con `failed: 0`.
- `passed` y `suite_passed` cuentan solo agregados limpios; nunca incluyen
  `flaky-pass`.
- `retry.rounds.length <= retry.max_additional_rounds`; todo intento con
  `round > 0` referencia una unidad reportada mediante `unit`; toda
  participación descrita produce los intentos correspondientes y no existe
  ejecución oculta.
- `summary.artifacts` cuenta descriptores lógicos y `artifact_bytes` suma sus
  tamaños aunque dos compartan objeto físico. Los cinco contadores de snapshot
  forman una partición exacta de `summary.snapshots`.
- Con `repeat.count > 1`, cada nodo del bosque participa exactamente una vez por
  iteración salvo bloqueo causal descrito por esa misma iteración; todos sus
  intentos usan `round: 0` y `unit: null`.
- Duración wall-clock, timestamps reales, PID, número de CPU, paths físicos y
  direcciones no aparecen en la forma JSON canónica. `virtual_time.elapsed_ns`
  sí aparece porque es una observación semántica determinista del dominio.
- Paths de source dentro de descriptors y failures son lógicos.

### 15.3 Failure y skip

Cuando `attempt.status` es `passed`, `skipped`, `blocked-setup` o
`blocked-skip`, su `failure` es `null`. En un estado de fallo ejecutado contiene
exactamente:

~~~json
{
  "kind": "panic",
  "code": "P0007",
  "error_type": null,
  "message": "assertion-failed: value == 42",
  "data": {
    "condition": "value == 42",
    "left": "41",
    "right": "42"
  },
  "source": {
    "file": "src/math_test.to",
    "line": 3,
    "column": 9
  },
  "comparison": {
    "left": "41",
    "right": "42"
  },
  "stack": []
}
~~~

- `kind` es `error`, `panic`, `resource-limit`, `timeout`, `crashed` o
  `infrastructure`.
- `code` es el `Pdddd`, el código propio de un pánico (15.7 del lenguaje) o
  el código versionado de tooling disponible; en otro caso es `null`.
- `data` son los datos de un pánico (15.7 y 22.2 del lenguaje), cada uno con
  su tipo de JSON; `null` en los demás kinds.
- `error_type` contiene la identidad nominal visible de un error recuperable y
  es `null` para los demás kinds.
- `message` es presentación humana y nunca actúa como identidad.
- `source` es una ubicación lógica o `null`: la del pánico, o la del `?` o
  `fail` por el que el error salió del test o del setup.
- `comparison` es, para un `assert` que falla en una comparación, sus dos
  lados como los muestra el mensaje (15.8 del lenguaje), `left` y `right`,
  para que una herramienta los compare; `null` en los demás casos.
- `stack` es un array posiblemente vacío de frames Tondo, sin paths físicos.
  Cada frame es `{"function": "depth", "source": {...}, "task": 0, "times": 3}`:
  `task` es `0` en la tarea que falló y crece en cada tarea que la lanzó, y
  `times` cuenta las repeticiones seguidas del mismo frame.

Un intento `blocked-setup` explica su causa únicamente mediante `blocked_by`;
el intento de suite señalado contiene el único objeto `failure` normativo. Un
fallo de teardown de suite no reemplaza failures de tests ya ejecutados ni
payloads de intentos anteriores.

`skip` solo es no nulo en el intento de test o suite que ejecutó
`testing.skip`. Contiene exactamente:

~~~json
{
  "reason": "requires the external search service",
  "source": {
    "file": "tests/search.to",
    "line": 9,
    "column": 9
  }
}
~~~

`reason` conserva el `String` exacto y `source` es la ubicación lógica de la
llamada. Un intento `blocked-skip` tiene `skip: null` y explica su razón
únicamente mediante `blocked_by`; el intento señalado contiene el único objeto
`skip` normativo. Dentro de un intento, `failure` y `skip` nunca son no nulos a
la vez.

Campos privados y payloads opacos no se serializan por reflection.

### 15.4 Lista machine-readable

`--list --test-format json` emite `tondo-test-list-0.1/1`. Comparte `edition`,
`target`, `compiled`, `selection`, `ownership`, `shard`, `order` y
`execution_plan`; añade la identidad del snapshot store, pero contiene
descriptores sin estado, phase, failure, skip, tags, artifacts, snapshots,
bloqueo, logs ni output:

~~~json
{
  "format": "tondo-test-list-0.1/1",
  "edition": "0.1",
  "target": {
    "name": "x86_64-linux",
    "profile": "hosted"
  },
  "compiled": true,
  "selection": {
    "kind": "all",
    "value": null
  },
  "ownership": {
    "mode": "auto",
    "source": ".github/CODEOWNERS",
    "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
  },
  "snapshot_store": {
    "format": "tondo-snapshot-store-0.1/2",
    "sha256": "3333333333333333333333333333333333333333333333333333333333333333"
  },
  "shard": null,
  "order": {
    "mode": "canonical",
    "seed": null,
    "algorithm": "id-byte-order-v1"
  },
  "execution_plan": [
    "application::unit::math::arithmetic::addReturnsSum"
  ],
  "suites": [
    {
      "id": "application::unit::math::arithmetic",
      "parent": null,
      "package": "application",
      "kind": "unit",
      "module": "math",
      "path": ["arithmetic"],
      "name": "arithmetic",
      "source": {
        "file": "src/math_test.to",
        "line": 1,
        "column": 7
      },
      "owners": ["@tondo/math"]
    }
  ],
  "tests": [
    {
      "id": "application::unit::math::arithmetic::addReturnsSum",
      "parent": "application::unit::math::arithmetic",
      "package": "application",
      "kind": "unit",
      "module": "math",
      "path": ["arithmetic", "addReturnsSum"],
      "name": "addReturnsSum",
      "source": {
        "file": "src/math_test.to",
        "line": 2,
        "column": 10
      },
      "owners": ["@tondo/math"],
      "bench": false,
      "fuzz": false
    }
  ]
}
~~~

Ambos arrays se ordenan por `id`. `suites` contiene las ancestras necesarias y
las suites descendientes del shard; `tests` contiene sus hojas.
`execution_plan` usa los mismos IDs exactamente una vez. `--allow-empty` permite
una selección previa vacía; un shard vacío válido produce ambos arrays y el plan
vacíos sin necesitar esa opción. `selection.kind` admite `glob` con el mismo
contrato de 15.1; la lista no incluye retry ni policy de flaky porque `--retry`
y `--allow-flaky` son inválidos con `--list`. Tampoco abre un artifact store. `snapshot_store.sha256` es exactamente el
hash de árbol previo definido en 15.7, no el hash aislado de un solo package.

### 15.5 Perfil JUnit XML

`--report junit=<path>` genera `tondo-junit-report-0.1/1` como XML 1.0 UTF-8. Es
un artefacto operacional para CI, no la fuente normativa ni reproducible del
resultado: incluye duración wall-clock. El reporte JSON `/1` continúa siendo la
forma canónica y sin pérdida.

El archivo comienza con `<?xml version="1.0" encoding="UTF-8"?>`, no lleva BOM,
usa `LF`, termina en un único `LF` y no contiene DTD, entities externas ni
processing instructions adicionales.

La raíz es `testsuites`. El exportador emite un `testsuite` plano por suite
Tondo y uno por módulo que contenga tests top-level; la jerarquía se conserva
mediante IDs y una property `tondo.parent`, no mediante nesting XML dependiente
del consumidor. Cada hoja produce exactamente un `testcase` en su contenedor
inmediato. El nombre de un `testsuite` es el ID completo de la suite Tondo o el
prefijo visible `package::kind::module` del contenedor top-level. Un testcase de
hoja usa su nombre local como `name`, el ID del contenedor como `classname` y su
ID completo en `tondo.id`.

La proyección de resultados es:

| Estado Tondo | JUnit |
|---|---|
| `passed` | `testcase` sin outcome hijo |
| `flaky-pass` | hijo `failure` con type `tondo.flaky-pass`; sin outcome hijo bajo `--allow-flaky` |
| `skipped`, `blocked-skip` | hijo `skipped` |
| `failed-error`, `failed-panic` | hijo `failure` |
| `resource-limit`, `timeout`, `crashed`, `infrastructure` | hijo `error` |
| `blocked-setup` | hijo `skipped` con estado Tondo explícito |

Un fallo agregado de setup o teardown de suite produce además un único testcase
sintético basado en su intento decisivo, con name `@setup` o `@teardown`,
classname igual al ID de suite y outcome `failure` o `error` según la tabla. Así
el reporte JUnit queda rojo sin duplicar la causa en cada descendiente
bloqueado. Usa
`tondo.synthetic: "suite-lifecycle"` para distinguirlo de una hoja y el ID
`<suite-id>::@setup` o `<suite-id>::@teardown`.

Una suite agregada como `flaky-pass` produce siempre un testcase sintético
`@flaky`, ID `<suite-id>::@flaky` y
`tondo.synthetic: "flaky-policy"`. Por defecto contiene un hijo `failure` de
type `tondo.flaky-pass`; con `--allow-flaky` se emite sin outcome hijo. Así la
policy no cambia su identidad ni los conteos `tests`, solo `failures`. El
`testsuite` conserva además el estado y todos los intentos en sus properties. Un
test hoja, independientemente de sus intentos, continúa produciendo un único
testcase agregado. Los fallos de intentos previos se preservan en
`tondo.attempts` y nunca crean testcases rojos adicionales.

Bajo repeat con count mayor que uno, una hoja que tuvo cualquier intento
distinto de `passed` debe
mantener JUnit rojo. Si su agregado ya proyecta `failure` o `error`, conserva
esa proyección. Si acabaría sin outcome rojo —por ejemplo `skipped`,
`blocked-skip` o una combinación que termina en pass— usa un hijo `failure` de
type `tondo.repeat-instability`, mensaje
`repeat observed a non-passing attempt` y body con `tondo.attempts`. No existe
policy que lo suprima.

Las `properties` con prefijo `tondo.` son la extensión versionada de este
perfil. El primer `testsuite` en orden de ID actúa como portador de metadata de
la ejecución y contiene:

~~~text
tondo.format
tondo.json_format
tondo.edition
tondo.target
tondo.compiled
tondo.selection
tondo.ownership
tondo.shard
tondo.order
tondo.seed
tondo.execution_plan
tondo.retry
tondo.repeat
tondo.artifact_store
tondo.snapshot_policy
tondo.policy
tondo.limits
tondo.summary
~~~

Cada `testsuite` que representa una suite Tondo y cada `testcase` contiene las
properties de nodo aplicables:

~~~text
tondo.id
tondo.parent
tondo.package
tondo.kind
tondo.module
tondo.path
tondo.name
tondo.status
tondo.decisive_attempt
tondo.attempts
tondo.stdout.encoding
tondo.stderr.encoding
tondo.artifacts
tondo.snapshots
tondo.virtual_time
tondo.source
tondo.owners
tondo.synthetic
~~~

Arrays, objetos y `null` se codifican como JSON compacto canónico dentro de
`value`; booleanos y números usan su token JSON y un string escalar usa su
contenido después del escaping XML ordinario. Las properties aparecen en el
orden listado, sin nombres duplicados; una property no aplicable se omite y una
aplicable cuyo valor es nulo se conserva como `null`. Los valores de ejecución
son los mismos del JSON `/1`;
`tondo.format` vale `tondo-junit-report-0.1/1` y `tondo.json_format` conserva
`tondo-test-report-0.1/1`. Las properties forman la representación completa de
los campos normativos; los elementos JUnit convencionales proyectan además el
subconjunto que los consumidores suelen mostrar.

`tondo.artifacts` y `tondo.snapshots` contienen los arrays del intento decisivo;
los intentos anteriores permanecen en `tondo.attempts`. JUnit nunca embebe los
bytes de un artifact ni el valor completo de un snapshot. Un consumidor resuelve
`artifact.object` contra el store externo producido por la misma invocación.

`tondo.virtual_time` contiene el array `virtual_time` del intento decisivo y es
`[]` cuando ese intento no creó dominios. Los dominios de intentos anteriores
permanecen además dentro de `tondo.attempts`; nunca se suman como si compartieran
un reloj. La property no cambia el atributo JUnit `time`.

En un hijo `failure` o `error` de un fallo agregado, el atributo `type` usa
`failure.code` del intento decisivo si existe y `failure.kind` en otro caso;
`message` usa su `failure.message` y el body contiene ese objeto como JSON
compacto. En `flaky-pass`, `type` es siempre `tondo.flaky-pass`, `message` es
`passed after a prior non-pass` y el body contiene el array completo `attempts`
como JSON compacto. Un hijo `skipped` usa la razón del intento decisivo como `message`
para un skip propio y `blocked by <id>` para un bloqueo. Las properties
conservan en todos los casos los intentos y referencias exactos.

Todo scalar no representable por XML 1.0 que aparezca en un atributo o elemento
JUnit convencional se muestra mediante el escape ASCII visible `\u{HEX}`; su
property estructurada conserva el valor exacto como JSON.
`system-out` and `system-err` contain the decisive attempt's UTF-8 text when
every scalar is legal XML 1.0 and the stream contains no CR. Otherwise their
entire content is padded standard Base64 of the original bytes; the ordered
`tondo.stdout.encoding` and `tondo.stderr.encoding` properties identify this
projection as `utf8` or `base64`, including `utf8` for an empty stream. This
also prevents XML newline normalization from changing CR bytes. JSON inside
XML properties and failure bodies escapes U+FFFE/U+FFFF with JSON `\uXXXX`
escapes before XML escaping, preserving parseable JSON and exact stream bytes.
Todos los
streams, tags, artifacts, snapshots, logs, failures y skips, incluidos los de
intentos anteriores, permanecen en `tondo.attempts` y en el reporte JSON
canónico.

Los atributos `tests`, `failures`, `errors`, `skipped` y `time` se calculan sobre
los testcases agregados realmente emitidos, incluidos sintéticos, nunca sobre el
número de intentos. El orden de testsuites sigue el ID, no completion order.
Dentro de cada testsuite se ordena `@setup`, después `@flaky`, después hojas por
ID y por último `@teardown`; los elementos ausentes no ocupan posición. Shard,
seed, algoritmo, retry, repeat y stores se incluyen aunque no haya hojas
por `--allow-empty` o por un shard vacío. En ese caso se emite un único
`testsuite` de cero casos
llamado `@tondo-plan`, con `tondo.synthetic: "empty-plan"`, únicamente como
portador de la metadata de ejecución.

`time` usa segundos no negativos en decimal ASCII, sin exponente y con hasta
nueve dígitos fraccionarios obtenidos de un reloj monotónico. En `testcase`
representa la suma de tiempo activo de todos los intentos de esa hoja o nodo
sintético; un intento bloqueado aporta cero. En `testsuite` es la suma de sus
testcases y en `testsuites` la suma de sus suites hijas. Nunca representa el
intervalo wall-clock del contenedor, para no contar paralelismo de forma
dependiente del scheduler.

El perfil no promete que cada consumidor muestre properties o jerarquía de la
misma forma. Para preservar todos los campos y bytes, una invocación CI debe
solicitar ambos formatos en la misma ejecución:

~~~text
tondo test \
    --report junit=artifacts/tests.xml \
    --report json=artifacts/tests.json
~~~

### 15.6 Fallo de compilación

Si la compilación falla:

- `compiled` vale `false`.
- `suites`, `tests` y `execution_plan` están vacíos porque ningún setup ni body
  se ejecutó.
- `retry.rounds` está vacío y repeat no inicia iteraciones; un fallo de
  compilación no consume intentos.
- En un reporte de ejecución, todos los contadores de `summary` valen `0`.
- Los diagnostics se emiten por stderr mediante el formato solicitado con
  `--diagnostic-format`.
- El reporte JSON no copia diagnostics como strings.
- No se produce JUnit ni manifest de artifacts, porque no existe una ejecución
  que proyectar.
- No se abre update mode ni se modifica un snapshot store.

### 15.7 Snapshot store canónico

El snapshot store de un paquete de test es el directorio `snapshots/` de la raíz
del paquete, con un archivo por snapshot:

~~~text
snapshots/<kind>/<module>/<suites...>/<test>/<name>.snap
~~~

Los directorios siguen el ID del test o suite que alcanzó el snapshot, sin el
paquete: `application::unit::invoice::rendersInvoice` y el nombre
`invoice-text` son `snapshots/unit/invoice/rendersInvoice/invoice-text.snap`.
El archivo contiene exactamente el texto comparado (9.7), en UTF-8, sin escapar,
envolver ni añadir un `LF` final. Así cada snapshot se revisa como un archivo de
texto ordinario y dos tests no chocan en un merge.

Todo lo que hay bajo `snapshots/` debe ser un directorio o un archivo `.snap`
regular en UTF-8 al menos tres niveles por debajo, el `<kind>`, el `<module>` y
el test. Cualquier otro archivo, un symlink o un archivo que no es UTF-8 hace
inválido el input de proyecto antes de ejecutar, con un mensaje que nombra el
path. Un archivo cuyo test ya no existe en el árbol es stale pero válido: update
lo conserva y nunca lo borra implícitamente. Un store ausente está vacío; en
check mode cada snapshot alcanzado produce `missing` y en update mode se crean
sus archivos.

El hash conjunto `snapshot_policy.before_sha256`/`after_sha256` es:

~~~text
SHA-256(
    "tondo-snapshot-tree-v2\0" ||
    for each package in PackageId order:
        UTF8(package_id) || 00 || u64be(file_count) ||
        for each file in order of its path's UTF-8 bytes:
            UTF8(path) || 00 || sha256(file_bytes)
)
~~~

`path` es relativo a `snapshots/` con `/` como separador. `\0` y `00`
representan un único byte cero, `u64be` ocho bytes big-endian, y cada
`sha256(file_bytes)` aporta sus 32 bytes binarios, no su texto hexadecimal. El
campo exterior serializa el digest final como 64 hexadecimales lowercase.

Update conserva los archivos no alcanzados y reemplaza atómicamente cada archivo
creado o cambiado. No elimina archivos obsoletos ni cambia snapshots de paquetes
fuera de la selección compilada.

El store es input/output test-only: entra en el plan y reportes de test, nunca en
la interfaz o artefacto de producción. El runner rechaza un symlink dentro del
store.

### 15.8 Artifact store canónico

El root efectivo contiene `manifest.json` y `objects/`. Cada object path usa el
SHA-256 lowercase de sus bytes y su contenido es exactamente el
`Array[Byte]` adjunto.
El manifest es JSON canónico UTF-8, termina en un único `LF` y tiene:

~~~json
{
  "format": "tondo-test-artifacts-0.1/1",
  "objects": [
    {
      "sha256": "4444444444444444444444444444444444444444444444444444444444444444",
      "size": "128",
      "path": "objects/4444444444444444444444444444444444444444444444444444444444444444"
    }
  ],
  "attachments": [
    {
      "node": "application::unit::http::returnsResponse",
      "attempt": 1,
      "name": "http-response",
      "media_type": "application/json",
      "sha256": "4444444444444444444444444444444444444444444444444444444444444444"
    }
  ]
}
~~~

`objects` se ordena por `sha256` y deduplica contenido; `attachments` se ordena
por `node`, `attempt` y `name`. Cada referencia apunta a un intento y descriptor
existentes en el resultado normativo que la misma invocación serializa —o
serializaría— como reporte `/1`; solicitar un archivo JSON no es requisito para
producir artifacts. Unknown fields, duplicados, tamaños/hashes inconsistentes o
paths no derivados son inválidos.

Los objects se escriben de forma inmutable y atómica. El manifest solo se
reemplaza después de terminar la ejecución y serializar todos los descriptores.
Un object preexistente solo se reutiliza después de comprobar que es un archivo
regular con tamaño y SHA-256 exactos; cualquier colisión o corrupción usa exit
`3` y no publica el manifest nuevo.
Objects huérfanos de invocaciones anteriores son cache, no forman parte del
store lógico y pueden recolectarse. El runner no sigue symlinks dentro del root,
no ejecuta contenido y no interpreta media types.

### 15.9 Eventos

`--test-format events` escribe en stdout `tondo-test-events-0.1/1`: un objeto
JSON compacto por línea, en el orden en que el runner conoce lo que cuenta,
para que un editor muestre cada resultado cuando llega. Cada línea tiene
`event`:

- `pass`, al empezar cada pasada (una iteración del plan o una ronda de
  retry): `format`, `iteration`, `round` y `tests`, los ids de los tests que
  ejecuta en orden canónico.
- `start`, al empezar una suite o un test: `id`, `suite`, `iteration` y
  `round`.
- `output`, cuando se sabe qué suite o test escribió algo: los campos de
  `start` y `stdout` o `stderr`, con la forma de 15.1. Llega después de su
  `start` y antes de su `end`, en trozos que no siguen las líneas.
- `end`, al conocerse el resultado de un intento: los campos de `start` y
  `status`, `duration_ms`, `failure`, `skip`, `logs`, `warnings`, `stdout`, `stderr`,
  `benchmarks` y `fuzz`, con los valores del intento en el reporte (15.3). Un test bloqueado por su
  suite tiene `end` sin `start`. Su `end` repite todo lo que el intento
  escribió.
- `fuzz`, con `--fuzz`, una vez por segundo mientras una llamada a
  `testing.fuzz` busca, y al terminar: los campos de `start` y `name`,
  `inputs`, `elapsed_ms`, `corpus`, `coverage` y `new_ms`, el tiempo desde
  que encontró algo nuevo (15.15).
- `report`, la última línea: `report` es el reporte `tondo-test-report-0.1/1`
  completo, el mismo de `--test-format json`, que decide el resultado de
  cada test tras sus retries.

Con varios `--jobs` los eventos de trabajadores distintos se intercalan; los
de un trabajador conservan su orden. Si la compilación falla, la única línea
es `report`, con `compiled` en `false` (15.6). Una invocación interrumpida
(7.10) no escribe `report`. `duration_ms` es el tiempo medido y no es
determinista; el reporte no lo contiene.

### 15.10 Cobertura

`--report coverage=<path>` escribe `tondo-coverage-0.1/1`, en una línea:

~~~json
{
  "format": "tondo-coverage-0.1/1",
  "files": [
    {
      "file": "src/shapes.to",
      "lines": [{ "line": 10, "count": 4 }],
      "functions": [{ "name": "area", "line": 9, "count": 2 }],
      "branches": [
        {
          "branch": { "line": 10, "column": 5 },
          "line": 11,
          "column": 9,
          "label": "Shape.Circle(r)",
          "count": 1
        }
      ]
    }
  ],
  "summary": {
    "lines": { "found": 10, "hit": 6 },
    "functions": { "found": 5, "hit": 3 },
    "branches": { "found": 7, "hit": 4 }
  }
}
~~~

`files` va en orden de path lógico, y en cada uno las líneas por número, las
funciones por la línea de su nombre y los caminos por su rama y su lugar.
`branch` es dónde empieza la rama, y `line` y `column`, dónde empieza el
camino. `summary` cuenta las líneas, funciones y caminos que hay y los que se
ejecutaron. `--report lcov=<path>` da lo mismo como tracefile de LCOV, con
`SF`, `FN`, `FNDA`, `BRDA` (una rama por bloque, en orden), `DA` y sus
totales, para las herramientas que lo leen.

### 15.11 Benchmarks

Con `--bench`, el campo `bench` del reporte dice cuánto midió cada benchmark y
en qué máquina, para no comparar como iguales medidas de máquinas distintas:

~~~json
{
  "time_ms": 3000,
  "toolchain": "tondo 0.1.0",
  "os": "linux",
  "arch": "x86_64",
  "cpu": "AMD Ryzen 9 5950X 16-Core Processor",
  "cpus": 32,
  "load": {"start": 2.150, "end": 2.470}
}
~~~

`cpu` es el modelo del procesador como lo nombra el sistema, o la arquitectura
si no lo nombra; `cpus`, los hilos que puede ejecutar a la vez; `load`, la carga
de la máquina en el último minuto al empezar y al acabar los benchmarks, `null`
donde el sistema no la da. Cuando una de ellas pasa de `cpus`, la máquina estaba
ocupada: el reporte acaba con una nota que lo dice, con la carga y los
procesadores, y que los tiempos no se comparan y las instrucciones sí; lo mismo
de una línea base medida así. Un `--max-regression` juzgado por tiempo da su
veredicto igual, marcado como medido bajo carga. Le siguen
`baseline` y `max_regression_percent`, `null` sin `--baseline`, `--against` ni
`--max-regression`, `regression_by`, `time` o `instructions`, y `hooks`, lo que
el runtime hacía además de medir mientras los benchmarks corrían, que paga cada
asignación: uno `{"hook", "why", "at"}` por cada cosa que lo encendió, con
`hook` `tools` (las asignaciones muestreadas y contadas para las herramientas),
`budget` (un presupuesto de memoria) o `leaks` (los objetos contados uno a uno
para buscar fugas), `why` qué lo encendió y `at` dónde, `null` si no fue un
lugar del programa. Un programa que lee sus métricas cuenta para las
herramientas desde que empieza (14.25 de la librería estándar), así que un
test que las lee enciende `tools` para todos los benchmarks de su proyecto. El
reporte acaba con una nota por cada uno, que dice qué, por qué y dónde, y que
lo que asigna cuesta más que en un programa sin ello. Una línea base guardada es
`{"kind": "saved", "path", "toolchain", "os", "arch", "cpu", "load"}`, con la
máquina donde se midió y la carga, si estaba ocupada, y una revisión, `{"kind": "revision", "ref", "commit"}`. Cada
benchmark de un intento tiene esta forma:

~~~json
{
  "name": "parse 10",
  "runs_per_sample": 367839,
  "samples": 50,
  "ns_per_op": {
    "median": 16.138,
    "mean": 16.179,
    "min": 16.017,
    "max": 16.890,
    "deviation": 0.107
  },
  "allocations_per_op": 0.000,
  "bytes_per_op": 0.000,
  "region_allocations_per_op": 0.000,
  "region_bytes_per_op": 0.000,
  "regions_set_up_per_op": 0.000,
  "regions_used_per_op": 0.000,
  "instructions_per_op": 61.000,
  "cycles_per_op": 72.412,
  "branch_misses_per_op": 0.012,
  "l1d_misses_per_op": 0.004,
  "l1i_misses_per_op": 0.001,
  "layouts_ns_per_op": null,
  "samples_ns_per_op": [16.890, 16.478, 16.310],
  "baseline": {
    "ns_per_op": 15.020,
    "allocations_per_op": 0.000,
    "bytes_per_op": 0.000,
    "instructions_per_op": 61.000,
    "instructions_change_percent": 0.000,
    "counters_change_percent": {
      "cycles": 7.120, "branch_misses": null, "l1d_misses": null, "l1i_misses": null
    },
    "change_percent": 7.443,
    "interval_percent": [6.210, 8.115],
    "verdict": "slower",
    "regressed": "7.4% slower"
  }
}
~~~

`runs_per_sample` son las ejecuciones del cuerpo en cada muestra y `samples`,
cuántas hay; `samples_ns_per_op` da los nanosegundos por ejecución de cada una,
en el orden en que se tomaron. `deviation` es la mediana de las distancias a la
mediana. `baseline` es `null` sin línea base o para un benchmark que no tiene;
da la mediana, las asignaciones, los bytes y las instrucciones de la línea
base, el cambio de las instrucciones y el de la mediana y su intervalo en
porcentaje, el veredicto y, con `--max-regression`, por qué empeoró, o `null`.
`layouts_ns_per_op` son las medianas de cada orden con `--layouts`, o `null`.
`instructions_per_op`, `cycles_per_op`, `branch_misses_per_op`,
`l1d_misses_per_op` y `l1i_misses_per_op`, y sus cambios, son `null` donde no
se contaron (10.4); en `counters_change_percent`, también el de un evento que
pasa menos de una vez cada mil instrucciones. Las medidas, en nanosegundos,
asignaciones, bytes o porcentajes, son números decimales con exactamente tres
decimales, sin exponente.

### 15.12 Líneas base de benchmarks

`--save-baseline` escribe `tondo-bench-baseline-0.1/1`, en una línea: la
máquina, como el campo `bench` del reporte sin `baseline` ni
`max_regression_percent`, y las medidas de cada benchmark de cada test, en el
orden del reporte:

~~~json
{
  "format": "tondo-bench-baseline-0.1/1",
  "environment": {
    "time_ms": 3000,
    "toolchain": "tondo 0.1.0",
    "os": "linux",
    "arch": "x86_64",
    "cpu": "AMD Ryzen 9 5950X 16-Core Processor",
    "cpus": 32,
    "load": {"start": 2.150, "end": 2.470}
  },
  "benchmarks": [
    {
      "test": "app::unit::app::parsing",
      "name": "parse 10",
      "runs_per_sample": 367839,
      "allocations_per_op": 0.000,
      "bytes_per_op": 0.000,
      "region_allocations_per_op": 0.000,
      "region_bytes_per_op": 0.000,
      "regions_set_up_per_op": 0.000,
      "regions_used_per_op": 0.000,
      "instructions_per_op": 61.000,
      "cycles_per_op": 72.412,
      "branch_misses_per_op": 0.012,
      "l1d_misses_per_op": 0.004,
      "l1i_misses_per_op": 0.001,
      "layouts_ns_per_op": null,
      "samples_ns_per_op": [16.890, 16.478, 16.310]
    }
  ]
}
~~~

`--baseline` lee ese formato y compara cada benchmark con el del mismo test y
el mismo nombre.

### 15.13 Reportes para personas

`--report markdown=<path>` y `--report html=<path>` cuentan lo que encontró
una invocación para leerlo, no para procesarlo: su forma no es normativa más
allá de sus secciones, y una herramienta lee el reporte JSON. Ambos dicen el
resultado y los tests que pasaron, fallaron, se omitieron o quedaron
bloqueados, y el tiempo; después, cuando las hay:

- `Failures`: cada test o suite que falló o quedó bloqueado, con lo que dice
  la salida para personas, y con `--record`, la orden que depura su grabación
  y dónde se separan sus ejecuciones que pasaron y fallaron (8.11);
- `Skipped`: cada test omitido, con su razón;
- `Benchmarks`: dónde se midieron y con qué se comparan, y por benchmark su
  test, su nombre, su tiempo por ejecución, su dispersión, sus asignaciones y
  bytes, sus instrucciones donde se contaron, y con una línea base su cambio y
  su veredicto; y los que empeoraron
  más que `--max-regression`;
- `Coverage`: las líneas, funciones y ramas que se ejecutaron de cada archivo
  y del total.

El Markdown sirve como comentario de una pull request o resumen de un job de
CI. El HTML es un archivo que no carga nada ni ejecuta scripts: dibuja en SVG
las muestras de cada benchmark, el cambio con su intervalo y la cobertura de
cada archivo.

### 15.14 Fuzz store canónico

El fuzz store de un paquete de test es el directorio `fuzz/` de su raíz, con
un archivo por entrada que falló (10.6):

~~~text
fuzz/<kind>/<module>/<suites...>/<test>/<name>/<hash>.json
~~~

Los directorios siguen el ID del test, sin el paquete, como los de
`snapshots/` (15.7), y después el nombre de la llamada, con los caracteres que
no son letras, dígitos, `.`, `_` ni `-` como `_`. El archivo contiene el JSON
que `json.encode` escribe para la entrada, en UTF-8, sin `LF` final; `<hash>`
son los 16 primeros dígitos hexadecimales en minúsculas del SHA-256 de esos
bytes, así que la misma entrada encontrada dos veces es el mismo archivo. Se
añade al repositorio como cualquier fuente: `tondo test` lo ejecuta, y solo
`--fuzz` escribe en él. Un archivo cuyo test o llamada ya no existe es stale
pero válido. El corpus de `target/fuzz/` o de `--fuzz-corpus` tiene la misma
forma.

### 15.15 Fuzzing

Con `--fuzz`, el campo `fuzz` del reporte da los límites de la búsqueda:

~~~json
{
  "time_ms": null,
  "timeout_ms": 1000,
  "memory_mib": 2048,
  "corpus": "target/fuzz"
}
~~~

`time_ms` es `--fuzz-time` o `null` si la búsqueda siguió hasta Ctrl-C o hasta
que fallaron todas las llamadas. Cada llamada de un intento, en su `fuzz`,
tiene esta forma:

~~~json
{
  "name": "parse",
  "inputs": 480122,
  "search": {
    "elapsed_ms": 12034,
    "corpus": 312,
    "coverage": {"reached": 186, "total": 214},
    "timeouts_not_repeated": 0,
    "searched_again": 0
  },
  "input": {
    "json": "\"[[\\u0000\"",
    "file": "fuzz/unit/app/parsesAnyDocument/parse/3f2a9c4e81d07b55.json",
    "seed": null,
    "reduced_from": 214,
    "reduction_timed_out": false
  }
}
~~~

`inputs` cuenta las entradas que ejecutó el cuerpo. `search` es `null` sin
`--fuzz`; `coverage` cuenta los contadores (10.3) que alguna entrada alcanzó y
los que hay. `timeouts_not_repeated` cuenta las entradas que pasaron de
`--fuzz-timeout` y terminaron a tiempo cuando se ejecutaron solas, en la
búsqueda o al reducir (10.6), y `searched_again` las veces que la búsqueda de
la llamada volvió a empezar por ellas. `input` es `null` si ninguna entrada
falló, y si no la entrada con la que falló el intento: su JSON; el archivo del
store, desde la raíz del paquete, o `null` para una semilla, cuyo índice da
`seed`; y con `--fuzz`, en `reduced_from`, los bytes de la entrada antes de
reducirla, y `reduction_timed_out`, `true` si los 30 segundos de la reducción
terminaron antes de llegar a la más simple y `false` si no.

### 15.16 Series de compiladores

`--series` con `--json` escribe `tondo-series-0.1/1` en la salida estándar,
en una línea, y lo que dice para personas en la de errores, con la salida de
la comparación del conjunto. `variables` dice cuántas tiene el entorno en que
mide, y `revisions` cada revisión de base a head, con
el sha256 de su `tondo`, si cambia lo que se construye y, por proyecto, cuándo
se midió (segundos desde 1970) y si ahora (`now`) o en la caché. `steps` da
cada commit que cambia su `tondo` frente al anterior: los benchmarks que movió,
con sus instrucciones, asignaciones, bytes y la mediana de su tiempo antes y
después, y los tamaños. `whole` da el reporte JSON de la comparación del
conjunto por proyecto (15.1), `regressions` cada benchmark que empeoró en él
con el commit al que se atribuye, o `null`, y `failed` los tests que fallaron
con alguna revisión:

~~~json
{
  "format": "tondo-series-0.1/1",
  "series": {
    "base": "29acb3af…",
    "head": "b5530f8b…",
    "variables": 55,
    "sources": [{"project": "bench/tondo", "sha256": "…"}],
    "revisions": [
      {"revision": "29acb3af…", "subject": "…", "sha256": "0d1b0461…", "changes": true,
       "measured": [{"at": 1795700000, "now": true}]}
    ],
    "steps": [
      {"revision": "e3766ff9…", "parent": "29acb3af…", "sha256": "…", "parent_sha256": "0d1b0461…",
       "rows": [{"project": "bench/tondo", "test": "bench::unit::bench::texts", "name": "chars ascii",
                 "before": {"instructions_per_op": 9995.0, "allocations_per_op": 0.0,
                            "bytes_per_op": 0.0, "ns_per_op": 460.4},
                 "after": {"instructions_per_op": 10012.0, "allocations_per_op": 0.0,
                           "bytes_per_op": 0.0, "ns_per_op": 458.7}}],
       "sizes": [{"project": "bench/tondo", "before": 14713400, "after": 14745216}]}
    ],
    "whole": [{"project": "bench/tondo", "report": {"format": "tondo-test-report-0.1/1"}}],
    "regressions": [{"project": "bench/tondo", "test": "…", "name": "…", "commit": "e3766ff9…"}],
    "failed": []
  }
}
~~~

## 16. Conformidad

La conformidad se comprueba con los tests del repositorio: los casos de
`tests/cases`, los proyectos de `tests/testing` y los tests de integración que
los ejecutan en cada plataforma de CI. El compilador nativo implementa hoy:

- `suite` y `test`: grammar, formato, árbol estático, identidades y los
  diagnósticos `E2001` a `E2006`;
- unit companions e integration roots (5.2 a 5.4);
- de `std.testing`, `log`, `tags`, `failNow` y `skip`;
- trabajadores (7.1), lifecycle de suite (7.3), timeouts (7.8) y los estados
  `passed`, `skipped`, `failed-error`, `failed-panic`, `timeout`, `crashed`,
  `blocked-setup` y `blocked-skip`;
- los selectores `--filter`, `--glob` y `--exact`, `--shard`, el orden canónico
  y aleatorio con `--seed`, `--retry` con `flaky-pass` y `--allow-flaky`,
  `--repeat`, CODEOWNERS, `--list`, `--jobs`, `--timeout`, `--show-output`,
  `--allow-empty` y `--deny-skips`, con la salida humana;
- los reportes `tondo-test-report-0.1/1`, `tondo-test-list-0.1/1` y
  `tondo-junit-report-0.1/1` con `--test-format json` y `--report`, y
  `--diagnostic-format`;
- `testing.attach` con el artifact store en `target/test-artifacts` o
  `--artifacts`, y `testing.snapshot` de un `String` o del JSON de un valor,
  con `ignore`, `matches` y `replace`, sobre un archivo por snapshot y
  `--update-snapshots`;
- `testing.withVirtualTime` con `settle` y `advance`, y los pánicos `P2003` a
  `P2005`;
- los benchmarks: `testing.bench` y `testing.keep`, `--bench` y
  `--bench-time`, `P2009` y su reporte; las líneas base con
  `--save-baseline`, `--baseline` y `--against`, y `--max-regression`
  (10.4, 15.11, 15.12);
- los reportes para personas en Markdown y HTML (15.13);
- los perfiles de tests y benchmarks con `--profile` (10.5);
- `testing.fuzz` con sus semillas y el fuzz store, `E2007`, `P2010` y `P2011`,
  y su campo `fuzz` en la lista, el reporte y los eventos; y la búsqueda de
  `--fuzz` guiada por los contadores del código del proyecto y de sus
  dependencias, con mutaciones que conocen la forma de la entrada y toman
  valores de los literales y de las comparaciones, `--fuzz-time`,
  `--fuzz-corpus`, `--fuzz-timeout`, `--fuzz-memory`, los crashes, Ctrl-C y la
  reducción de la entrada que falla (10.6, 15.14, 15.15).

Queda pendiente rechazar la mezcla de `Instant` de dominios distintos (7.9).

## 17. Referencia rápida

### Declaración

~~~tondo
test behaviorName {
    assert(condition)
}
~~~

### Suite

~~~tondo
suite behaviorGroup {
    let resource = Resource.acquire()?
    let configuration: String = resource.configuration()
    defer Resource.release(resource)

    test firstBehavior {
        assert(run(configuration))
    }

    suite nestedGroup {
        test secondBehavior {
            assert(runAgain(configuration))
        }
    }
}
~~~

### Fallible y suspensión

~~~tondo
test loadsValue {
    let value = loadValue()?
    assert(value == expected)
}
~~~

### Cleanup que espera

~~~tondo
suite serviceGroup {
    let service = Service.start()?
    defer Service.stop(service)

    test responds {
        assert(service.ping().ready)
    }
}
~~~

### Log, tags, evidencia, fallo inmediato y skip

~~~tondo
import std.testing

test externalBehavior {
    testing.tags([
        "component": "payments",
        "kind": "integration",
    ])
    testing.log("starting external behavior")
    testing.attach("request", "application/json", requestBytes())
    testing.snapshot("response", responseText())

    if not prerequisiteAvailable() {
        testing.skip("requires the external prerequisite")
    }

    if not behaviorIsCorrect() {
        testing.failNow("behavior was not correct")
    }
}
~~~

### Tabla

~~~tondo
test handlesCases {
    for (input, expected) in cases {
        assert(transform(input) == expected)
    }
}
~~~

### Tiempo virtual

~~~tondo
import std.testing

test expiresAtDeadline {
    let timeout = operationTimeout()

    testing.withVirtualTime((clock) {
        let result = spawn operation(timeout)
        clock.advance(timeout)
        assert(result.wait() == OperationOutcome.TimedOut)
    })?
}
~~~

### Benchmark

~~~tondo
import std.testing

test sorting {
    let values = shuffled(10_000)
    testing.bench("sort 10000", () => values.sorted())
}
~~~

### Fuzzing

~~~tondo
import std.testing

test parsesAnyDocument {
    testing.fuzz("parse", ["{{}}", "[1, 2]"], (text: String) {
        _ = json.parse(text)
    })
}
~~~

### Comandos

~~~text
tondo test
tondo test --list
tondo test --filter parser
tondo test --glob 'application::integration::**::creates*'
tondo test --exact application::unit::parser::rejectsInvalidToken
tondo test --exact application::integration::users::userApi
tondo test --retry 2
tondo test --retry 2 --allow-flaky
tondo test --repeat 20
tondo test --jobs 4
tondo test --shard 2/8
tondo test --order random --seed 5eed
tondo test --codeowners auto
tondo test --deny-skips
tondo test --update-snapshots --jobs 1
tondo test --artifacts target/test-artifacts
tondo test --test-format json
tondo test --bench --bench-time 5
tondo test --bench --save-baseline main
tondo test --bench --against origin/main --max-regression 5
tondo test --fuzz
tondo test --fuzz --fuzz-time 60 --fuzz-corpus /cache/fuzz
tondo test \
    --report junit=artifacts/tests.xml \
    --report json=artifacts/tests.json
~~~

### Regla de diseño

> `suite` aporta jerarquía y lifecycle léxico; `test` identifica una hoja
> aislada. `std.testing` controla y anota el nodo mediante un envelope
> estructurado que nunca se expone como valor, conserva artifacts/snapshots por
> intento y puede abrir un dominio temporal prestado, determinista y opt-in
> sobre las APIs de producción. Ownership, inputs, sharding, orden y reportes
> son políticas explícitas del runner; glob selecciona sin depender del host,
> retry confirma un fallo y repeat busca inestabilidad en fronteras nuevas.
> El cleanup que espera reutiliza `defer`, no hooks. El resto del código continúa
> siendo Tondo ordinario.
