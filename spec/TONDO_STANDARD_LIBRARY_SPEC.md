# Tondo Standard Library: especificación base

**Línea de desarrollo de la librería:** `draft`

**Estado:** borrador normativo; Tondo y STD-0.1 todavía no
se han publicado

**Edición de lenguaje compatible:** Tondo 0.1

**Última actualización:** 2026-08-24

---

## Índice

1. [Propósito y estado](#1-propósito-y-estado)
2. [Relación con las demás especificaciones](#2-relación-con-las-demás-especificaciones)
3. [Identidad, versiones y compatibilidad](#3-identidad-versiones-y-compatibilidad)
4. [Namespace, módulos y prelude](#4-namespace-módulos-y-prelude)
5. [Clases de disponibilidad y capabilities](#5-clases-de-disponibilidad-y-capabilities)
6. [Forma de las APIs](#6-forma-de-las-apis)
7. [Ausencia, errores y pánicos](#7-ausencia-errores-y-pánicos)
8. [Ownership, mutación y recursos](#8-ownership-mutación-y-recursos)
9. [Sincronía, suspensión y cancelación](#9-sincronía-suspensión-y-cancelación)
10. [Texto, bytes, paths y formato](#10-texto-bytes-paths-y-formato)
11. [Determinismo, orden y coste](#11-determinismo-orden-y-coste)
12. [Frontera de implementación](#12-frontera-de-implementación)
13. [Distribución reproducible](#13-distribución-reproducible)
14. [Catálogo cerrado de STD-0.1](#14-catálogo-cerrado-de-std-01)
15. [Contrato exigido a cada módulo](#15-contrato-exigido-a-cada-módulo)
16. [Testing y conformidad](#16-testing-y-conformidad)
17. [Evolución de la API](#17-evolución-de-la-api)
18. [Características deliberadamente diferidas](#18-características-deliberadamente-diferidas)
19. [Integración del borrador actual](#19-integración-del-borrador-actual)
20. [Checklist de publicación](#20-checklist-de-publicación)

---

## 1. Propósito y estado

Esta especificación define la arquitectura pública de la Standard Library de
Tondo. Su objetivo es que las APIs concretas puedan crecer sobre una base
pequeña, regular y predecible sin trasladar accidentalmente decisiones del host,
del compilador o de una implementación particular al lenguaje.

Este documento fija de forma normativa:

- La identidad y el versionado de la librería.
- La relación entre versión de stdlib, edición de lenguaje, target, perfil y
  capabilities.
- El namespace reservado `std` y el catálogo de módulos de STD-0.1.
- La frontera entre el prelude, los métodos de tipos intrínsecos y los módulos
  importados.
- Las reglas comunes de nombres, errores, ownership, recursos, suspensión,
  determinismo, coste y portabilidad.
- La distribución cerrada, reproducible y fijada por hashes.
- Los requisitos de documentación, tests y conformidad de cada API.
- La integración con el corpus vivo del borrador actual.

Esta revisión no fija todavía:

- Las declaraciones completas de cada módulo.
- El conjunto exacto de variantes y payloads de cada error.
- Los métodos concretos de strings, colecciones e iteradores.
- Las declaraciones exhaustivas de consola, filesystem, procesos, concurrencia,
  codecs adicionales, regex, UUID y logging.
- Las declaraciones exhaustivas de cada operación de JSON, MessagePack y
  Protobuf; este documento sí fija sus owners, arquitectura y garantías comunes.
- La representación interna de ningún tipo.

Una firma ilustrativa, un ejemplo del lenguaje o una operación interna no se
convierte en API de STD-0.1 hasta que su módulo cumpla la
[sección 15](#15-contrato-exigido-a-cada-módulo).

### 1.1 Objetivos

La Standard Library debe ser:

1. **Pequeña:** cada concepto tiene una superficie mínima y justificada.
2. **Regular:** las mismas reglas de error, ownership y espera se aplican en
   todos los módulos.
3. **Explícita:** I/O, reloj, entorno, proceso y demás efectos aparecen en el
   módulo, la firma y la capability.
4. **Portable sin fingir:** una diferencia inevitable entre targets se declara;
   no se oculta detrás de datos falsamente universales.
5. **Determinista donde sea posible:** ningún orden o dato ambiental se filtra
   por accidente.
6. **Eficiente de forma visible:** una API documenta sus costes y no exige
   allocation o copia innecesarias para ser cómoda.
7. **Amigable para personas, LLMs y herramientas:** un nombre tiene un
   significado canónico y las alternativas no se multiplican.
8. **Implementable por terceros:** el comportamiento se expresa mediante
   contratos y observaciones, no mediante detalles privados de la VM.
9. **Rápida por construcción:** las APIs permiten streaming, préstamos,
   especialización y vectorización sin exigir materializaciones intermedias.

### 1.2 No objetivos

STD-0.1 no intenta:

- Replicar las APIs de un sistema operativo.
- Exponer una clase o wrapper para cada concepto imaginable.
- Convertir todo helper útil en parte del prelude.
- Ocultar fallos de host mediante valores por defecto.
- Proporcionar reflection dinámica sobre valores o carga dinámica. La metadata
  estática y descriptiva de `std.reflect` no es una excepción abierta a esta
  regla. Las funciones de C se declaran con `extern fn` (16.16 del lenguaje);
  `std.ffi` (19.3) solo nombra sus tipos y da memoria y strings para C.
- Congelar el layout, calling convention o estrategia de memoria del backend
  nativo.
- Añadir sintaxis, keywords, coerciones o reglas de inferencia.
- Convertir networking, calendario civil, regex, logging o sincronización
  compartida en semántica implícita del lenguaje; Tondo 0.1 los ofrece como APIs
  estándar explícitas y acotadas.

### 1.3 Lenguaje normativo

En este documento:

- **Debe** expresa un requisito de conformidad.
- **No puede** expresa una prohibición.
- **Puede** expresa una libertad de implementación que no altera observables.
- **STD-0.1** nombra el milestone de producto.
- **0.1.0** nombra únicamente la futura primera versión pública completa de la
  stdlib; no identifica el estado actual.
- **Draft** nombra el único contrato vivo durante el desarrollo de Tondo 0.1.

### 1.4 Inspiraciones aplicadas

La stdlib selecciona ideas, no clones de APIs:

- **Go:** módulos pequeños con owner claro, protocolos `Reader`/`Writer`,
  errores como valores y generación schema-first para Protobuf.
- **Kotlin:** serializers generados en compile time y configuración mediante
  valores nominales, sin reflection de valores en el hot path.
- **Rust:** traits estáticos, iteradores concretos, ownership visible y el
  enfoque de serialization dirigida por tipos.
- **Zig:** costes y allocation visibles, fallback escalar simple y cálculo en
  build time reproducible; Tondo aísla ese cálculo en `tondo-meta` en vez de
  mezclarlo con evaluación constante ordinaria.
- **.NET:** vistas prestadas tipo `Span`, readers/writers incrementales y
  source generation para evitar reflection y materializaciones.
- **Odin:** procedimientos y datos explícitos, sin contextos ambientales
  implícitos.

Cuando dos ecosistemas ofrecen varias formas equivalentes, Tondo conserva una
sola shape que encaje con su sistema de tipos y ownership.

---

## 2. Relación con las demás especificaciones

La Standard Library no redefine el lenguaje ni el toolchain. Los contratos se
reparten así:

| Documento | Autoridad |
|---|---|
| [`TONDO_LANGUAGE_SPEC.md`](./TONDO_LANGUAGE_SPEC.md) | Sintaxis, tipos, ownership, tareas, módulos, imports, prelude, intrinsics, `derive` y límites de reflection |
| [`TONDO_TOOLCHAIN_SPEC.md`](./TONDO_TOOLCHAIN_SPEC.md) | Proyectos, `tondo.toml`, dependencias, `tondo.lock`, caché y comandos |
| [`TONDO_TESTING_SPEC.md`](./TONDO_TESTING_SPEC.md) | Testing Tondo 0.1, runner y núcleo sellado de `std.testing` |
| Este documento | API estándar, reglas comunes, catálogo de módulos y distribución de la stdlib |

Si una API estándar no puede expresarse sin cambiar sintaxis, resolución,
ownership, inferencia o efectos, primero requiere una nueva edición del lenguaje.
La stdlib no puede introducir esa semántica mediante un nombre especial que el
compilador reconozca en secreto.

Si una operación necesita host o implementación privilegiada, su enlace se
describe mediante el toolchain. El binding privilegiado implementa una firma
Tondo ya especificada; no inventa la firma ni amplía sus capabilities.

Si una API elimina boilerplate mediante `derive` o generación, la stdlib define
el trait y el comportamiento observable, el lenguaje limita la autorización y
el modelo semántico, y el toolchain fija provider, inputs, sandbox, hashes y
outputs. El código generado no recibe una semántica paralela ni acceso dinámico
a valores.

### 2.1 Identidad de compatibilidad

Una API estándar nunca se evalúa en abstracto. Su identidad efectiva es la
tupla:

~~~text
stdlib version
+ standard PackageId
+ standard content hash
+ language edition
+ compiler interface format
+ target
+ profile
+ capability registry
+ selected capabilities
+ selected standard source sets
~~~

Dos builds que difieren en uno de estos componentes no comparten
automáticamente interfaces ni artefactos. El toolchain debe admitir la
combinación completa o rechazarla antes de typecheckear al consumidor.

### 2.2 Separación entre contrato y estado de implementación

Cada familia de API mantiene tres estados distintos:

1. **Especificada:** firmas y comportamiento normativo cerrados.
2. **Implementada:** existe una ruta de compilador/runtime que la ejecuta.
3. **Conforme:** supera el corpus público aplicable en su target.

Ninguno implica los otros por sí solo. Un nombre no se anuncia como parte de
0.1.0 hasta alcanzar los tres.

---

## 3. Identidad, versiones y compatibilidad

### 3.1 Versión independiente

La versión de la Standard Library es independiente de:

- La edición del lenguaje.
- La versión del compilador.
- La versión del runtime.
- La versión del formato de interfaz.
- La identidad del target.

Una distribución declara explícitamente qué combinaciones soporta. No se
deduce compatibilidad porque dos componentes compartan `0.1` en su nombre.

### 3.2 Forma de versión

Las releases públicas usan:

~~~text
MAJOR.MINOR.PATCH
~~~

Incluso antes de 1.0, Tondo no utiliza la excepción habitual que permite romper
compatibilidad libremente en cada minor de la serie cero:

- `PATCH` corrige una implementación o documentación sin cambiar una API
  pública válida ni sus observables normativos.
- `MINOR` añade APIs o targets compatibles y puede ampliar garantías sin
  reinterpretar fuente válida.
- `MAJOR` permite cambios incompatibles deliberados.

Un cambio normativo incompatible nunca se disfraza de corrección `PATCH`.

### 3.3 PackageId estándar

Cada build selecciona exactamente un `PackageId` estándar. La distribución
actual del draft utiliza:

~~~text
toolchain:std:draft
~~~

El identificador es inmutable: esos bytes no pueden republicarse con otro
contenido. El lockfile registra además el SHA-256 exacto de la distribución.
PackageId e integridad cumplen funciones distintas y ambos participan en la
identidad del build.

Otro toolchain puede utilizar otro PackageId para su implementación conforme.
Sus tipos nominales no son intercambiables accidentalmente con los de la
distribución de referencia.

El descriptor de la distribución runtime selecciona además, para el grafo meta
separado, su paquete build-only compatible:

~~~text
toolchain:std-meta:draft
~~~

Ese paquete contiene `std.meta` y los providers estándar. El proyecto no repite
la asociación en cada manifest; el lockfile sí materializa ambos PackageIds y
SHA-256 exactos. El companion no forma parte del grafo runtime ni hace visible
`std.meta` al programa final. La separación permite que cada grafo conserve una
única distribución `std`; no autoriza dos versiones dentro del mismo grafo.

### 3.4 Una sola stdlib por grafo

El namespace `std` resuelve a una única distribución en todo el grafo cerrado.
No existen aliases, imports versionados ni dos versiones simultáneas de `std`
dentro del mismo build.

Una dependencia fuente se compila contra la stdlib seleccionada por el plan
cerrado. Una interfaz precompilada producida contra otra identidad estándar se
rechaza o se reconstruye desde fuentes; no se enlaza por parecido estructural.

Esta regla evita que `String`, `Path`, `Duration` o un error estándar cambien de
identidad a mitad del programa.

### 3.5 Compatibilidad de fuente

Son cambios incompatibles, como mínimo:

- Retirar o renombrar un módulo, tipo, función, método, constante o variante.
- Cambiar un parámetro, resultado, error, constraint, receiver o variadicidad.
- Añadir o retirar `unsafe`.
- Cambiar una operación infallible por fallible o a la inversa.
- Añadir una variante a un enum que el consumidor puede comprobar
  exhaustivamente.
- Retirar una capability o un target anunciado.
- Hacer más débil una garantía pública de orden, atomicidad o complejidad.
- Hacer que código válido seleccione otra declaración por añadir un método.
- Cambiar ownership, capacidades estructurales o la acción de salida de un recurso.
- Convertir un dato portable en dato dependiente del host.

Añadir un módulo o una declaración es compatible solo cuando no cambia
resolución ni significado de fuente existente.

### 3.6 Actualización explícita

El compilador nunca selecciona “la última stdlib”. Actualizar exige:

1. Elegir una versión exacta compatible.
2. Cambiar de forma explícita el manifiesto o la configuración de toolchain.
3. Materializar un lockfile nuevo con PackageId y hash.
4. Resolver de nuevo source sets, capabilities e interfaces.
5. Ejecutar la conformidad aplicable.

El comando que automatice estos pasos pertenece a un futuro gestor de paquetes.
La compilación continúa siendo cerrada y offline.

---

## 4. Namespace, módulos y prelude

### 4.1 Namespace reservado

`std` es un namespace reservado por el lenguaje y resuelto por el toolchain.
Un paquete de usuario no puede:

- Llamarse `std`.
- Declarar un alias de dependencia `std`.
- Añadir módulos al namespace `std`.
- Sustituir una declaración estándar mediante orden de búsqueda.

Un import estándar sigue la sintaxis ordinaria:

~~~tondo pseudocode
import std.console
import std.time
~~~

El import introduce únicamente el último segmento, salvo alias explícito. No
hay wildcard imports, apertura global del módulo ni reexport implícito.

### 4.2 Prelude mínimo

La stdlib 0.1.0 no añade nombres al prelude definido por la edición de lenguaje.
En particular, no introduce implícitamente:

- I/O.
- Paths o filesystem.
- Tiempo.
- Environment.
- Formato.
- Testing.
- Errores de host.

Los tipos y funciones de estas familias se obtienen mediante un módulo
calificado o mediante inferencia desde una llamada ya calificada.

Cambiar el prelude exige el proceso de compatibilidad de la especificación del
lenguaje; una minor de stdlib no puede hacerlo.

### 4.3 Propietario canónico

Cada declaración pública tiene un único propietario canónico:

- Un tipo de librería pertenece a un módulo exacto.
- Una función libre pertenece a un módulo exacto.
- Un método inherente pertenece al tipo exacto sobre el que se publica.
- Un trait pertenece a un módulo exacto.
- Un error pertenece al módulo que define su semántica o a un módulo común
  explícito; no se copia con distinta identidad entre módulos.

Los módulos estándar pueden mencionar tipos de otro módulo en sus firmas, pero
no los duplican ni crean aliases públicos solo para ahorrar un import. La
documentación siempre muestra el propietario canónico.

### 4.4 Métodos de tipos intrínsecos

`String`, `Array`, `Map`, `Set`, `Range`, `Option`, `Result` e
`Iterator` pertenecen al lenguaje, pero sus APIs no intrínsecas pertenecen a la
versión estándar seleccionada.

Para esos tipos:

- El toolchain carga los métodos publicados desde la interfaz estándar exacta.
- Los métodos se consideran propiedad canónica del tipo intrínseco, no
  extensiones globales.
- Un paquete de usuario continúa sin poder añadir métodos inherentes a esos
  tipos.
- El compilador no puede atribuir semántica especial a un método salvo que la
  especificación del lenguaje ya lo declare intrinsic.
- La implementación portable debe ser código Tondo cuando sea posible.
- Añadir un método respeta las reglas de compatibilidad de 3.5.

No se publican simultáneamente `array.append(array, value)` y
`array.append(value)` como dos formas equivalentes. Una operación cuyo
propietario natural es un valor se expresa como método; una operación ambiental,
un constructor sin receptor o una combinación simétrica se expresa como función
del módulo.

### 4.5 Grafo de módulos

El grafo estándar es acíclico. Las dependencias siguen esta dirección:

~~~text
superficie intrínseca y módulos core
    -> tipos y abstracciones portables
        -> módulos capability-gated
            -> adaptadores privilegiados del target
~~~

Un módulo core no puede depender de un módulo hosted ni consultar una
capability. `std.testing` puede consumir APIs públicas de producción, pero la
producción no puede depender de `std.testing`.

### 4.6 Ausencia de inicialización global

Importar un módulo estándar:

- No ejecuta código.
- No abre recursos.
- No lee reloj, entorno, filesystem, red o entropía.
- No crea threads ni tasks.
- No registra callbacks.
- No modifica stdout o stderr.

Todo efecto comienza en una llamada visible desde `main`, un script, un test o
una función alcanzada desde ellos.

---

## 5. Clases de disponibilidad y capabilities

### 5.1 Cinco clases

Cada declaración estándar pertenece exactamente a una clase:

| Clase | Disponibilidad |
|---|---|
| **Core** | En todo target que anuncie STD-0.1 |
| **Capability-gated** | Solo cuando el target selecciona la capability exacta |
| **Test-only** | Solo dentro del grafo cerrado de `tondo test` |
| **Build-only** | Solo dentro del target hermético `tondo-meta`; nunca en un artefacto de aplicación |
| **Target-specific** | Solo en una interfaz que identifica expresamente ese target |

STD-0.1 evita APIs target-specific salvo que no exista un contrato portable
honesto. Una operación target-specific permanece en un módulo estándar
claramente documentado o se difiere; no se hace pasar por portable.

### 5.2 Capabilities

STD-0.1 utiliza el registro `tondo-capabilities-draft` definido por el toolchain:

~~~text
clock
civil-clock
console
dynamic-linking
entropy
environment
filesystem
network
process
threads
~~~

Que una capability esté registrada no significa que STD-0.1 la publique ni que
un target la implemente.

Una capability es:

- Parte de la identidad del build.
- Una condición de admisión estática.
- Un límite máximo de efectos que el target puede proporcionar.

No es:

- Garantía de que una operación concreta tendrá éxito.
- Permiso ambiental implícito para cualquier módulo.
- Un booleano consultado dinámicamente por fuente ordinaria.
- Una forma de saltarse errores recuperables.

### 5.3 Ausencia estática

Cuando falta una capability:

- El módulo o la declaración condicionada no existe en la interfaz seleccionada.
- Importarla o utilizarla produce `E1008`.
- El compilador nombra la capability ausente.
- No se instala un stub que siempre devuelve `Unsupported`.
- No se selecciona otra API “parecida”.

Un proyecto que soporte varios targets utiliza source sets explícitos. Tondo no
introduce `#if`, reflection de capabilities ni control de flujo ambiental.

### 5.4 Tipos portables y operaciones hosted

Un módulo puede contener un núcleo core y una extensión capability-gated cuando
la separación conserva una identidad coherente. El caso inicial es `std.time`:

- `Duration` y sus operaciones puras son core.
- Las operaciones que consultan o esperan contra un proveedor monotónico
  requieren `clock`.
- El calendario civil, parsing y aritmética son core cuando el target ha
  seleccionado el bundle de zonas versionado. Consultar la hora de pared
  requiere la capability separada `civil-clock`; relacionarla con un
  `Instant` requiere además `clock`.
- El target y la capability forman parte de la interfaz, por lo que la
  disponibilidad parcial nunca es ambigua.

Esta forma no autoriza a mezclar arbitrariamente declaraciones core y hosted.
Cada módulo debe justificar la separación en su matriz de disponibilidad.

### 5.5 `std.testing` no concede host

`std.testing` es test-only, no una capability. Importarlo no concede:

- `console`.
- `filesystem`.
- `environment`.
- `clock`.
- `process`.
- `network`.
- `threads`.

Sus logs, tags, attachments, snapshots y tiempo virtual utilizan el envelope
sellado del runner. `withVirtualTime` sustituye únicamente el proveedor
monotónico que el programa ya podría utilizar; no habilita otra operación de
host.

---

## 6. Forma de las APIs

### 6.1 Una forma canónica

Antes de publicar dos operaciones parecidas, la especificación debe demostrar
que representan contratos distintos. No se añaden aliases por familiaridad con
otro lenguaje.

En particular:

- No se duplican función libre y método para la misma operación.
- No se añade un sufijo `Async`: una operación que espera es una función ordinaria.
- No se añade un prefijo `try`; `! E` ya muestra que la operación falla.
- No se ofrecen variantes que solo cambian entre tuple y argumentos.
- No se usan booleanos para elegir comportamientos con semántica distinta.
- No se oculta una operación peligrosa detrás de un nombre cómodo.

### 6.2 Convenciones de nombres

Las declaraciones siguen las convenciones del lenguaje:

- Tipos, traits y variantes: `PascalCase`.
- Funciones, métodos, parámetros y fields: `camelCase`.
- Constantes de módulo: `PascalCase`.
- Módulos: una palabra minúscula o `camelCase`.
- Acrónimos como palabras: `Utf8Error`, `Value`, `userId`.

Los módulos usan nombres completos cuando una abreviatura no sea universal. Una
abreviatura aceptada no crea también un alias largo.

### 6.3 Parámetros y configuración

Tondo no tiene overload por firma. La stdlib utiliza:

- Parámetros ordinarios para datos obligatorios.
- Parámetros nombrados cuando mejoran claridad sin cambiar la firma.
- Un parámetro con valor por defecto para una decisión opcional, como
  `fs.remove(path, recursive: true)`.
- Un record `Options` nominal cuando existen varias decisiones opcionales.
- Un enum cuando un valor elige modos semánticamente distintos.
- Un variádico homogéneo únicamente cuando cero o más valores del mismo tipo
  forman naturalmente una secuencia.

Un record de opciones:

- Tiene un propietario de módulo exacto.
- Expone una construcción canónica completa o un valor inicial explícito.
- No lee defaults del entorno.
- No utiliza combinaciones de fields inválidas sin validarlas.

Lo que lee datos de fuera del programa y los acota toma
`limits: <Nombre>Limits = <Nombre>Limits.Default`, con ese nombre de parámetro
en todas las APIs, en la llamada que lee o en la que construye lo que leerá
después (un cliente, un servidor). Es un record de su
módulo, llamado por él (`RegexLimits`, `IoLimits`, `GzipLimits`; `http` tiene
dos lados, `ClientLimits` y `ServerLimits`). Sus campos de tamaño o de
profundidad empiezan por `max` y dicen su unidad (`maxBodyBytes`,
`maxNestingDepth`). Su constante `Default` escribe cada valor como lo que es
(`16 * 1024 * 1024`), y se cambia con `with`. Un plazo en el mismo record
conserva su nombre (`headTimeout`).

### 6.4 Resultado y shape

Una API devuelve:

- Un valor concreto cuando existe un resultado materializado.
- `T?` cuando la ausencia es normal y no necesita explicación.
- `T ! E` cuando la operación puede fallar de forma recuperable.
- `impl Iterator[T] + Bounds` cuando produce una secuencia lazy de tipo concreto
  oculto.
- Un owner afín cuando transfiere un recurso con cleanup obligatorio.
- `Unit` solo cuando la finalización normal no necesita payload.

No utiliza:

- Enteros centinela.
- Strings vacíos para representar ausencia.
- `null`.
- Un error dentro de un valor de éxito.
- Output parameters para evitar devolver un valor ordinario.

### 6.5 Dispatch estático

Los algoritmos genéricos usan traits y protocolos estáticos. La API no introduce
por conveniencia:

- Reflection de métodos.
- Lookup por string.
- Vtables ocultas.
- Boxing obligatorio de closures.
- `fn(...)` uniforme cuando `Call`, `CallMut` o `CallOnce` conserva mejor el
  callable concreto.

Un resultado `impl Bound` publica todos los bounds que el consumidor necesita y
no permite observar el tipo concreto.

---

## 7. Ausencia, errores y pánicos

### 7.1 Elección

La stdlib utiliza:

- `Option` para ausencia esperada sin causa adicional.
- `Result` para un fallo recuperable que el caller debe manejar o propagar.
- Pánico para una violación de contrato del programador o una invariante rota.
- Error del toolchain para incompatibilidad de build anterior a la ejecución.
- Aborto de implementación únicamente para agotamiento irrecuperable definido
  por el lenguaje.

Filesystem inexistente, permisos, encoding inválido, proceso no creado, stream
cerrado y fallo de reloj no son pánicos.

### 7.2 Errores públicos nominales

Una frontera pública prefiere un error nominal del módulo:

~~~tondo pseudocode
pub enum ReadError {
    // Variantes fijadas por la especificación concreta del módulo.
}
~~~

Las uniones de error son apropiadas para composición local. Una API pública
puede utilizarlas únicamente cuando cada miembro ya es parte deliberada y
estable de su contrato. No depende de conversiones automáticas `From`.

Cada error público debe:

- Ser accesible desde toda firma que lo exponga.
- Tener variantes cerradas y exhaustivas.
- Declarar payloads portables.
- Declarar `Copy`, `Equatable`, `Key`, `Send` o `Share` solo cuando sus payloads
  y semántica lo permiten.
- Separar clasificación programática de representación humana.

Añadir una variante observable es un cambio incompatible.

### 7.3 Datos nativos

Un error portable no convierte en semántica estable:

- `errno`.
- Códigos Win32.
- Textos localizados del sistema.
- Paths físicos no declarados.
- PID, handle o dirección.
- Timestamps wall-clock.

Un módulo puede exponer información nativa mediante una API target-specific
separada. La lógica portable no depende de ella.

### 7.4 Display de errores

El programa decide mediante el tipo, la variante y sus payloads, nunca parseando
`Display`.

Salvo que un módulo lo declare expresamente:

- El texto de `Display` es diagnóstico humano, no protocolo serializado.
- No se localiza según ambiente implícito.
- No incluye valores secretos ni identificadores no deterministas.
- Una versión `PATCH` puede mejorar el texto sin cambiar la clasificación.

Los formatos machine-readable tienen su propia versión y schema.

#### 7.4.1 Límites superados

Un límite superado es un error recuperable que lleva el número, en una variante
(`io.IoError.TooLarge(Int)`) o en el error del formato. Su `Display` tiene
siempre la misma forma: qué lo superó, el límite en la unidad que lee una
persona, el campo que lo fija y el código que lo sube. Un límite con techo, como
la profundidad, que la pila de una tarea acota, rechaza un valor por encima del
techo donde se usan los límites, con un error de la misma forma que dice el
techo y por qué; nunca lo recorta en silencio.

### 7.5 Pánicos documentados

Cada API enumera todas sus clases de pánico alcanzables desde entrada segura. No
se utiliza “puede panic” como cláusula abierta.

Una API segura:

- Valida todo dato que pueda provenir de entrada no confiable.
- Devuelve error para fallos recuperables.
- Solo panica cuando el caller rompe una precondición local y comprobable o el
  lenguaje ya define esa clase, como bounds u overflow comprobado.
- Nunca produce comportamiento indefinido.

### 7.6 Cancelación no es un error implícito

La cancelación estructurada conserva el contrato del lenguaje. No amplía
automáticamente `E`. Una API puede publicar un error nominal de cancelación solo
cuando solicitar u observar cancelación sea parte explícita de su semántica.

---

## 8. Ownership, mutación y recursos

### 8.1 Firma completa

El contrato de una operación incluye:

- Si recibe el valor, `ref`, `mut` o `var`.
- Si copia, mueve, presta o consume cada argumento.
- Si devuelve storage independiente, una vista o un owner.
- Las capacidades estructurales del resultado.
- La acción de salida de cada recurso que devuelve.

La documentación no puede contradecir una firma usando expresiones vagas como
“puede modificar” o “quizá consume”.

### 8.2 Receptores

Se utiliza:

- `self` para observación por valor compatible con el contrato `Copy` o para
  consumo visible de un owner.
- `ref self` para observación sin copia ni movimiento.
- `mut self` para mutación con extensión fija.
- `var self` para reemplazo o cambio estructural.

Una operación no exige `var` cuando `mut` basta. Una consulta no exige copia
cuando `ref` conserva mejor valores afines.

### 8.3 Semántica de valor

`String`, arrays, maps, sets y otros valores estándar preservan su semántica
lógica aunque una implementación utilice COW, small-value optimization,
interning o fusión.

Una optimización no puede alterar:

- Igualdad.
- Orden de iteración.
- Independencia después de mutar.
- Identidad explícita.
- Pánicos y errores.
- Momento visible de evaluación.
- Cleanup.

### 8.4 Recursos externos

Un archivo, proceso activo, stream one-shot, lock u otro recurso:

- Es un owner afín, salvo que sea un handle compartido como los de `std.sync`.
- Declara su acción de salida (8.10 del lenguaje): qué hace al abandonarse y qué
  hace durante un pánico.
- Ofrece una operación explícita que lo libera antes y devuelve sus errores.
- No depende del GC ni de un finalizador de usuario.

Cada tipo afín publica una sola operación de cierre para cada outcome. No
ofrece simultáneamente `close`, `dispose` y `release` como sinónimos.

### 8.5 Iteradores y vistas

Una API de secuencia elige deliberadamente:

- `Array[T]` para materialización poseída.
- Slice de `Array[T]` para una vista indexable con las reglas del lenguaje.
- `impl Iterator[T]` para producción lazy síncrona.
- Un owner afín cuando iterar mantiene un recurso abierto.

La API documenta:

- Orden.
- Número máximo o conocido de elementos.
- Si consume la fuente.
- Si conserva préstamos.
- Si puede fallar durante iteración.
- Qué acción de salida tiene un cursor que posee un recurso.

No materializa un array de forma oculta detrás de una API anunciada como lazy.

---

## 9. Tareas, esperas y cancelación

### 9.1 Esperas sin colores

Las operaciones de la librería son funciones ordinarias. Una operación que
espera a otra tarea o al host —un `Join`, un canal, un timer, un archivo, un
socket o un proceso— detiene la tarea actual, no el thread, y devuelve su
resultado lógico como cualquier llamada (11.10 de la especificación del
lenguaje). No existen marcas `suspends` ni `selectable`, variantes `Async` ni
wrappers `Task`/`Future`.

### 9.2 Una forma por operación

STD-0.1 no duplica operaciones como `read` y `readAsync`. Cada operación tiene
una sola forma: esperar es la forma normal de una operación que espera, y
construir un plan inerte o consultar metadata ya disponible no espera. La
concurrencia se obtiene con `spawn` sobre cualquier llamada.

### 9.3 Tareas, grupos y canales

`spawn`, `Join[T]`, `Group[T]` y los canales pertenecen al lenguaje y al preludio
(11.11–11.14 de la especificación del lenguaje):

~~~tondo pseudocode
pub fn Join.wait(self): T
pub fn Join.wait(self, timeout: time.Duration): T?
pub fn Join.cancel(self)

pub fn Group[T](): Group[T]
pub fn Group.add(var self, job: Join[T])
pub fn Group.wait(self): Array[T]                      // todos, sin cancelar ninguna
pub fn Group[R ! E].waitOrCancel(self): Array[R] ! E   // el primer error cancela las demás
pub fn Group.next(var self): T?                        // y `for value in group`
pub fn Group.cancel(self)
pub fn Group.length(self): Int
pub fn Group.isEmpty(self): Bool

pub fn channel[T](capacity: Int): (Sender[T], Receiver[T])   // sin capacidad: sin límite
pub fn Sender.send(self, value: T)
pub fn Sender.close(self)
pub fn Sender.copy(self): Sender[T]
pub fn Sender.isClosed(self): Bool
pub fn Receiver.receive(self): T?
pub fn Receiver.receive(self, timeout: time.Duration): T?
pub fn Receiver.isClosed(self): Bool
~~~

`wait` y `receive` admiten el argumento nombrado opcional `timeout`, y `channel`
su capacidad opcional; son formas intrínsecas del preludio, no sobrecargas que
un módulo pueda declarar.

`std.tasks` reúne lo que acompaña a las tareas del lenguaje (11.11–11.17):

~~~tondo pseudocode
pub fn limit(places: Int): Limit
pub type Limit
pub fn checkpoint()
pub fn cancelled(): Bool
~~~

`checkpoint()` y `cancelled()` son el punto donde se detiene un cálculo que no
espera y la pregunta de si debe hacerlo (lenguaje 11.15).

`limit` da un límite de `places` plazas para `within` (lenguaje 11.17); un
`Limit` es un valor que puede guardarse y compartirse, y todos los `within` que
lo usan comparten sus plazas.

### 9.4 Cancelación

La cancelación es cooperativa (11.15): una tarea cancelada se detiene en su
siguiente espera, ejecuta sus `defer`, libera sus valores y cancela sus propias
tareas pendientes. Cada operación que espera a un recurso externo documenta qué
datos parciales puede haber producido y qué cleanup completa al cancelarse. No se
promete interrumpir un cálculo que no espera.

### 9.5 Timeouts y deadlines

Un timeout se expresa con un `time.Duration`, nunca con un entero sin unidad, y
usa tiempo monotónico. `job.wait(timeout:)` y `receiver.receive(timeout:)` cubren
los casos frecuentes; `select` con `time.sleep` combina un límite con varias
operaciones. Ninguna API instala timeouts ocultos ni convierte un timeout en
pánico.

### 9.6 Scheduler y progreso

El runtime reparte las tareas entre varios threads, uno por núcleo, y las mueve
entre ellos libremente. Una operación de la librería que espera al host no
bloquea su thread: detiene la tarea y deja correr a las demás. La garantía de
progreso y sus límites se definen en 16.14 de la especificación del lenguaje.

---

## 10. Texto, bytes, paths y formato

### 10.1 Unicode

`String` conserva la semántica Unicode de la edición del lenguaje:

- UTF-8 válido.
- Valores escalares, no bytes ni grapheme clusters.
- Sin normalización implícita adicional.
- Sin locale ambiental.

Una API que opera por bytes, scalar, grapheme, palabra o locale lo expresa en
su nombre y contrato. STD-0.1 no promete segmentación por grapheme salvo API
específica.

`std.text` normaliza un texto a una de las formas de Unicode (UAX #15), que
dan la misma secuencia de escalares a textos que se ven igual:

~~~tondo
import std.text

text.normalize("cafe\u{301}") == "café"                    // NFC, la de por defecto
text.normalize("ﬁ", text.Normalization.Nfkc) == "fi"
~~~

~~~tondo pseudocode
pub enum Normalization { Nfc, Nfd, Nfkc, Nfkd }
pub fn normalize(text: String, form: Normalization = Normalization.Nfc): String
pub fn isNormalized(text: String, form: Normalization = Normalization.Nfc): Bool
~~~

NFC y NFD componen y descomponen los caracteres; NFKC y NFKD, además,
cambian los de compatibilidad por los que representan, como `ﬁ` por `fi`,
para comparar o hacer slugs. La versión de Unicode es la de la edición.

`std.text` también dice la categoría general y el script de un carácter, y
compara textos en el orden de un idioma:

~~~tondo
import std.text

text.category('é') == text.Category.LowercaseLetter
text.script('字') == text.Script.Han
let order = text.collator("es")
let sorted = ["zorro", "ñu", "nube"].sortedWith((a, b) => order.compare(a, b))   // nube ñu zorro
~~~

~~~tondo pseudocode
pub enum Category { UppercaseLetter, LowercaseLetter, TitlecaseLetter, ModifierLetter, OtherLetter,
    NonspacingMark, SpacingMark, EnclosingMark, DecimalNumber, LetterNumber, OtherNumber,
    ConnectorPunctuation, DashPunctuation, OpenPunctuation, ClosePunctuation, InitialPunctuation,
    FinalPunctuation, OtherPunctuation, MathSymbol, CurrencySymbol, ModifierSymbol, OtherSymbol,
    SpaceSeparator, LineSeparator, ParagraphSeparator, Control, Format, Surrogate, PrivateUse, Unassigned }
pub enum Script { Adlam, Ahom, …, Latin, …, Han, …, Common, Inherited, Unknown, … }
pub fn category(c: Char): Category
pub fn script(c: Char): Script

pub enum Strength { Primary, Secondary, Tertiary }
pub type Collator
pub fn collator(locale: String, strength: Strength = Strength.Tertiary, numeric: Bool = false): Collator
pub fn Collator.compare(self, a: String, b: String): Int
~~~

- `Category` son las treinta categorías generales de Unicode, con sus
  nombres largos; `Script`, cada script que tiene caracteres, en orden
  alfabético, con su nombre largo sin guiones bajos: `OldItalic`. `Common`
  es el de los caracteres que comparten muchos, como los dígitos y la
  puntuación; `Inherited`, el de las marcas que toman el del carácter de
  antes; `Unknown`, el de los que no están asignados. `Display` escribe el
  nombre de la variante.
- `collator` compara como el algoritmo de collation de Unicode con el orden
  de CLDR para `locale`, una etiqueta BCP 47: `es`, `sv`,
  `de-u-co-phonebk`. `und`, o un idioma sin orden propio, toma el de
  Unicode. `Primary` cuenta solo las letras, `a`, `á` y `A` son iguales;
  `Secondary`, también los acentos; `Tertiary`, también las mayúsculas.
  Con `numeric`, los dígitos se comparan por el número que escriben:
  `file2` va antes que `file10`. `compare` da -1, 0 o 1, como pide
  `sortedWith`.
- Los datos de collation solo los lleva el ejecutable que usa `collator`, y
  son de todos los idiomas, porque el idioma se elige al correr.

### 10.2 `String` y bytes

Texto y datos binarios no se convierten implícitamente:

- `String` siempre es UTF-8 válido.
- `Byte` es una unidad binaria nominal.
- `Array[Byte]` es la forma de los datos binarios en toda la librería: archivos,
  procesos, red y codecs leen y escriben `Array[Byte]`. No existe un tipo
  binario aparte.

Las conversiones son explícitas:

```tondo
let data = text.bytes()                 // Array[Byte]: los bytes UTF-8
let text = String.fromBytes(data)?      // String ! text.TextError
```

`bytes()` no falla. `String.fromBytes` valida UTF-8 estricto y devuelve
`TextError.InvalidData` ante bytes inválidos, sin producir un `String` parcial
ni insertar caracteres de reemplazo. Otros encodings pertenecen a
`std.encoding`.

Un byte se lee sin copiar los demás: `text.byteAt(offset)` da el `Byte` que
está en la posición `offset` de sus bytes UTF-8, contada desde 0 al principio.
Es una posición y no un índice: no cuenta desde el final, y una fuera de `0` a
`byteLength() - 1`, también negativa, es un pánico `P0001`. Un bucle sobre
`0..text.byteLength()` no paga esa comprobación.

### 10.3 Protocolos de I/O

`std.io` reúne los streams que comparten la consola, los archivos, los procesos
y la memoria. Un `Writer` es un destino de datos y un `Reader` una fuente; los
dos son handles compartidos (`Copy`, `Send` y `Share`): sus copias usan el mismo
stream, cada operación es atómica frente a las demás tareas, y el stream se
cierra cuando desaparece su última copia o con `close()`. Sus operaciones
esperan como cualquier llamada (sección 9), sin variantes `Async`, y no ocupan un
thread del scheduler mientras el host trabaja.

~~~tondo
import std.io

let buffer = io.Buffer()
let out = buffer.writer()
out.writeLine("first")?
out.write("second")?
console.println(buffer.text()?)          // "first\nsecond"

let input = io.reader("one\ntwo")
for {
    match input.readLine()? {
        some(line) => console.println(line),
        none => break,
    }
}

let (sink, source) = io.pipe()                  // lo que una tarea escribe, otra lo lee
spawn detached report(sink)
let copied = io.copy(source, io.multiWriter(file.writer(), console.stdout()))?
~~~

La superficie es:

~~~tondo pseudocode
pub enum IoError { Closed, InvalidData, Host, TooLarge(Int) }
pub type IoLimits = { maxLineBytes: Int }
pub const IoLimits.Default: IoLimits                        // 1 MiB
pub type Writer
pub type Reader
pub type Buffer

pub fn Writer.write(self, text: String): Unit ! IoError
pub fn Writer.writeLine(self, text: String): Unit ! IoError
pub fn Writer.writeBytes(self, data: Array[Byte]): Unit ! IoError
pub fn Writer.flush(self): Unit ! IoError
pub fn Writer.close(self): Unit ! IoError

pub fn Reader.readLine(self, limits: IoLimits = IoLimits.Default): String? ! IoError
pub fn Reader.read(self, max: Int): Array[Byte]? ! IoError
pub fn Reader.readText(self): String ! IoError
pub fn Reader.readBytes(self): Array[Byte] ! IoError
pub fn Reader.close(self): Unit ! IoError

pub fn Buffer(): Buffer
pub fn Buffer.writer(self): Writer
pub fn Buffer.reader(self): Reader
pub fn Buffer.text(self): String ! IoError
pub fn Buffer.bytes(self): Array[Byte]
pub fn Buffer.length(self): Int
pub fn Buffer.clear(self)

pub fn reader(text: String): Reader
pub fn discard(): Writer
pub fn pipe(capacity: Int = 65536): (Writer, Reader)
pub fn copy(from: Reader, to: Writer): Int ! IoError
pub fn multiWriter(writers: ...Writer): Writer
~~~

- `readLine` devuelve la siguiente línea sin su `\n` ni `\r\n`, o `none` al
  final. Una línea de más de `limits.maxLineBytes` bytes es
  `TooLarge(maxLineBytes)` y queda por leer: la misma llamada con un límite
  mayor la da desde su primer byte, y un programa que quiere descartarla lee
  hasta el salto de línea con `read`. `IoLimits` es el de los `readLine` de
  `io.Reader`, `fs.File` y `net.Stream`; el de la consola no tiene, porque es
  la entrada del propio programa. `read(max)` devuelve hasta `max` bytes, o
  `none` al final; `readText`
  lee el resto como texto y `readBytes` como bytes. Las operaciones de texto validan UTF-8 y devuelven
  `InvalidData`, como un stream comprimido (14.29) cuyos datos no son de su
  formato.
- Un `Writer` de archivo acumula lo escrito y lo entrega al host al llenarse,
  con `flush()`, con `close()` y al desaparecer su última copia; los errores de
  ese cierre implícito se pierden.
- Escribir en un stream cerrado, o en una pipe cuyo lector ya terminó, devuelve
  `Closed`. `Host` reúne los fallos que el host no permite distinguir.
- Un `Buffer` es memoria compartida: su `writer()` añade al final, su
  `reader()` lee lo que contiene en ese momento, y `text()`, `bytes()`,
  `length()` y `clear()` lo observan o vacían. `io.reader(text)` lee un texto
  fijo y `io.discard()` acepta todo sin guardarlo.
- `io.pipe()` une un `Writer` y un `Reader`: lo que una tarea escribe en uno,
  otra lo lee del otro, en orden y en cuanto se escribe, sin `flush`. Una
  escritura espera mientras hay `capacity` bytes sin leer; una lectura espera
  a que lleguen, y llega al final cuando el writer se cierra o desaparece su
  última copia. Si es el reader el que se cierra antes, las escrituras dan
  `Closed`. Así una tarea produce lo que otra consume, como el cuerpo de una
  respuesta que se envía mientras se genera (14.24.1).
- `io.copy(from, to)` escribe en `to` lo que lee de `from` hasta su final y
  devuelve cuántos bytes copió, sin cerrar ninguno de los dos.
- `io.multiWriter(writers)` es un writer que escribe en todos, en su orden:
  una escritura falla con el primer error de uno de ellos. `flush` los vacía a
  todos y `close` los suelta, como cualquier stream que escribe en otro.
- Un stream escrito con funciones del programa es una tarea que lee de un
  `pipe` y hace lo que quiera con lo que lee: el runtime no llama a código del
  programa en medio de una escritura.
- Los archivos (10.5), la consola (19.1) y los procesos (19.2) ofrecen sus
  streams como `Writer` y `Reader`, y `std.gzip` y `std.zstd` (14.29) los
  comprimen.
- Un stream que escribe en otro o lee de otro, como los de `std.gzip` y
  `std.zstd`, guarda una copia de ese otro. Su `close()` lo cierra a él: un
  writer escribe lo que le queda, y después ninguno de los dos admite más
  operaciones. Al otro solo lo suelta, y ese se cierra con su última copia: en
  ese momento si no queda otra, como en `gzip.writer(file.writer())`, y no
  mientras alguien más lo tenga, como `console.stdout()` o la respuesta de un
  servidor que sigue escribiendo. Así lo hacen también los `Writer` de
  `std.json`, `std.csv` y `std.log`, que escriben en un stream y nunca lo
  cierran.

### 10.4 Paths

Un path es un `String`. `std.path` ofrece operaciones léxicas, que no consultan
el filesystem ni resuelven enlaces:

```tondo
import std.path

path.join("docs", "guide.md")       // "docs/guide.md"
path.parent("docs/guide.md")        // some("docs")
path.fileName("docs/guide.md")      // some("guide.md")
path.extension("docs/guide.md")     // some("md")
path.isAbsolute("/etc/hosts")       // true
path.clean("docs//./api/../guide.md")                 // "docs/guide.md"
path.relative("content", "content/posts/a.md")        // some("posts/a.md")
path.matches("content/**/*.md", "content/posts/a.md") // true
```

`join` añade un componente, o devuelve el segundo cuando es absoluto. `parent`,
`fileName` y `extension` dan `none` cuando el path no tiene esa parte;
`extension` no incluye el punto. Un nombre de archivo que no es UTF-8 no puede
representarse: las operaciones de `std.fs` que lo encuentran devuelven
`FsError.InvalidName`.

```tondo pseudocode
pub fn clean(path: String): String
pub fn relative(from: String, to: String): String?
pub fn matches(pattern: String, path: String): Bool
```

- `clean` da el path más corto que nombra lo mismo léxicamente, como
  `path.Clean` de Go: une las `/` repetidas, quita cada `.`, cada `..` con el
  componente que lo precede, los `..` al principio de un path absoluto y la `/`
  final; un path vacío es `"."`. No resuelve enlaces, así que en el disco
  `a/enlace/..` puede no ser `a`.
- `relative` da el path que lleva de `from` a `to`, con `..` donde hace falta:
  `relative("a/b", "a/c/d")` es `some("../c/d")` y `relative("a", "a")` es
  `some(".")`. Es `none` cuando uno es absoluto y el otro no, o cuando `from`
  sube con `..` por encima de lo que se sabe de `to`.
- `matches` dice si el path entero casa con un patrón glob:
  - `*` casa con cualquier texto dentro de un componente, sin `/`, y `?` con
    un carácter que no es `/`;
  - `[abc]`, `[a-z]` y `[!abc]` con un carácter del conjunto, o de fuera de él;
  - `{md,markdown}` con una de las alternativas;
  - `**`, como componente entero, con cero o más componentes:
    `docs/**/*.md` casa con `docs/a.md` y con `docs/x/y/a.md`;
  - `\` hace literal el carácter que le sigue.

  Todo texto es un patrón: un `[` o un `{` sin cerrar casa consigo mismo. Un
  `.` al principio de un nombre no es especial: `*` casa con `.git`.

### 10.5 Filesystem

`std.fs` observa y cambia el filesystem. Sus operaciones esperan sin bloquear el
thread: el runtime las ejecuta en threads propios mientras la tarea espera, y las
demás tareas siguen corriendo. No tiene variantes `Async`.

```tondo
import std.fs

let config = fs.readText("config.toml")?
fs.writeText("out.txt", report)?
fs.appendText("app.log", "started\n")?
let image = fs.readBytes("logo.png")?
if fs.exists("cache") {
    fs.remove("cache", recursive: true)?
}
for name in fs.list("docs")? {
    console.println(name)
}

for entry in fs.walk("content")? {
    console.println("{entry.path}")         // content/posts, content/posts/a.md…
}
for page in fs.glob("content/**/*.md")? {
    publish(page)
}
let work = fs.createTemporaryDirectory()?    // /tmp/tondo-3f9c1a…
fs.setPermissions("deploy.sh", 0o755)?
for changes in fs.watch(["content", "layouts"])? {
    rebuild(changes)                         // [{ path: "content/a.md", kind: Modified }]
}

var file = fs.open("big.log", fs.OpenMode.Read)?
for {
    match file.readLine()? {
        some(line) => process(line),
        none => break,
    }
}
```

La superficie es:

```tondo pseudocode
pub enum FsError {
    NotFound
    PermissionDenied
    AlreadyExists
    NotADirectory
    IsADirectory
    InvalidData
    InvalidName
    Host(Int)
    TooLarge(Int)                // la línea pasó `io.IoLimits.maxLineBytes`
}
pub enum FileKind { File, Directory, Symlink, Other }
pub type Metadata = {
    kind: FileKind
    size: Int
    readOnly: Bool
    modified: time.DateTime
    permissions: Int
    inode: Int
    links: Int
    owner: Int
    group: Int
}
pub type Space = { total: Int, free: Int, available: Int }
pub type Entry = { path: String, kind: FileKind }
pub enum ChangeKind { Created, Modified, Removed }
pub type Change = { path: String, kind: ChangeKind }
pub enum OpenMode { Read, Write, Append, CreateNew, ReadWrite }
pub type File

pub fn readText(path: String): String ! FsError
pub fn readBytes(path: String): Array[Byte] ! FsError
pub fn writeText(path: String, text: String): Unit ! FsError
pub fn writeBytes(path: String, data: Array[Byte]): Unit ! FsError
pub fn appendText(path: String, text: String): Unit ! FsError
pub fn exists(path: String): Bool
pub fn metadata(path: String): Metadata ! FsError
pub fn list(path: String): Array[String] ! FsError
pub fn walk(root: String, enter: (fn(Entry): Bool)? = none, skipUnreadable: Bool = false): Array[Entry] ! FsError
pub fn glob(pattern: String, skipUnreadable: Bool = false): Array[String] ! FsError
pub fn createDirectory(path: String): Unit ! FsError
pub fn createTemporaryDirectory(directory: String? = none, pattern: String = ""): String ! FsError
pub fn createTemporaryFile(directory: String? = none, pattern: String = ""): String ! FsError
pub fn setPermissions(path: String, permissions: Int): Unit ! FsError
pub fn createSymlink(target: String, link: String): Unit ! FsError
pub fn createLink(target: String, link: String): Unit ! FsError
pub fn setModified(path: String, time: time.DateTime): Unit ! FsError
pub fn space(path: String): Space ! FsError
pub fn readSymlink(path: String): String ! FsError
pub fn realPath(path: String): String ! FsError
pub fn watch(paths: Array[String], settle: time.Duration? = none): Receiver[Array[Change]] ! FsError
pub fn rename(from: String, to: String): Unit ! FsError
pub fn copy(from: String, to: String): Unit ! FsError
pub fn remove(path: String, recursive: Bool = false): Unit ! FsError
pub fn open(path: String, mode: OpenMode): File ! FsError

pub fn File.readLine(var self, limits: io.IoLimits = io.IoLimits.Default): String? ! FsError
pub fn File.read(var self, max: Int): Array[Byte]? ! FsError
pub fn File.readText(var self): String ! FsError
pub fn File.write(var self, text: String): Unit ! FsError
pub fn File.writeBytes(var self, data: Array[Byte]): Unit ! FsError
pub fn File.flush(var self): Unit ! FsError
pub fn File.close(self): Unit ! FsError
pub fn File.lock(var self, shared: Bool = false): Unit ! FsError
pub fn File.tryLock(var self, shared: Bool = false): Bool ! FsError
pub fn File.writer(self): io.Writer
pub fn File.reader(self): io.Reader
```

- `readText`, `readLine`, `File.readText` y `list` validan UTF-8 y devuelven
  `InvalidData` o `InvalidName`.
- `writeText` y `writeBytes` escriben en un archivo temporal del mismo
  directorio y lo renombran: otro lector ve el contenido anterior o el nuevo,
  nunca uno a medias. El rename no promete durabilidad ante un corte de
  energía. El archivo nuevo conserva los permisos del que reemplaza, y un path
  que es un enlace escribe en el archivo que nombra, no en lugar del enlace.
- `exists` no sigue un enlace roto como existente; `metadata` describe la
  entrada misma, sin seguir enlaces. `size` es la longitud en bytes que da el
  host, y `readOnly` el atributo del host, no una predicción de permisos.
  `modified` es la última modificación del contenido según el host.
  `permissions` son los bits de modo de Unix, como `0o644`: leer, escribir y
  ejecutar para el dueño, su grupo y los demás; `setPermissions` los cambia.
  `inode` es el número de la entrada en su sistema de archivos, que comparten
  dos nombres del mismo archivo; `links`, cuántos nombres tiene; y `owner` y
  `group`, los ids de su dueño y de su grupo. En un árbol que no es el disco
  (`fs.memory()`, `embed.files`) son `0`, con un nombre.
- `setModified` cambia la fecha de modificación del contenido, la que leen
  `make` y las cachés. `space` da los bytes del sistema de archivos que tiene
  el path: `total`, `free` y `available`, los libres que el programa puede
  usar, sin los que el sistema guarda para sí.
- `File.lock` toma el bloqueo del archivo, exclusivo o compartido con
  `shared: true`, esperando a que quien lo tenga lo suelte, sin ocupar un
  hilo; `tryLock` no espera y dice si lo tomó. Cerrar el archivo lo suelta. Es
  el bloqueo aconsejado de Unix (`flock`): coordina a los programas que lo
  piden, y no impide leer ni escribir a los que no.
- `list` devuelve los nombres de las entradas, sin `.` ni `..`, ordenados por
  bytes.
- `walk` da el árbol bajo `root`, sin `root`: cada directorio antes de su
  contenido, y los hermanos ordenados por bytes, como en `list`. Cada `path` es
  `root` unido al camino de la entrada y limpio (`path.clean`), así que
  `walk(".")` da `posts/a.md`. Un enlace es una entrada `Symlink`, y lo que
  nombra no se recorre. Un directorio que no se puede leer hace fallar el
  recorrido con su error; con `skipUnreadable`, uno bajo `root` se deja
  fuera, sin su contenido. `enter` decide si se entra en cada directorio,
  que se da en cualquier caso: `entry => not entry.path.endsWith("/node_modules")`.
- `glob` da los paths que casan con el patrón (`path.matches`, 10.4), archivos y
  directorios, ordenados por bytes; un array vacío si no casa ninguno. Recorre,
  como `walk`, desde la parte del patrón sin comodines: `content/**/*.md`
  recorre `content`. Un patrón relativo parte del directorio actual y da paths
  relativos. `skipUnreadable` deja fuera, como en `walk`, los directorios que
  no se pueden leer.
- `createTemporaryDirectory` crea, en `directory` o en el directorio temporal
  del sistema (`TMPDIR`, o `/tmp`), un directorio vacío con un nombre que no
  tiene ningún otro, y devuelve su path; `createTemporaryFile` crea así un
  archivo vacío. El nombre es `pattern` con su último `*` cambiado por
  caracteres al azar, `"report-*.json"`, o con ellos al final si no tiene
  `*`; sin `pattern`, `tondo-*`. Un `pattern` con `/` es `InvalidName`. Solo
  el usuario que los crea puede leerlos. No se borran solos: el programa los
  borra con `remove`.
- `createSymlink` crea en `link` un enlace a `target`, que se guarda tal cual y
  puede no existir; uno relativo se lee desde el directorio del enlace.
  `createLink` crea un enlace duro: otro nombre del mismo archivo, que dura
  mientras dure alguno.
  `readSymlink` da el `target` de un enlace. `realPath` da el path absoluto y
  limpio de la misma entrada, con cada enlace resuelto, o `NotFound`.
- `watch` vigila los paths, con todo lo que contienen los directorios, y envía
  sus cambios por lotes: cuando pasa `settle` sin otro cambio (100 ms sin
  `settle`), un lote con cada path cambiado una vez, ordenados por bytes, y lo
  que le pasó en total: un archivo creado y después modificado es `Created`, y
  uno creado y borrado no aparece. Un rename es un `Removed` y un `Created`.
  El archivo temporal de `writeText` y `writeBytes` no aparece: el archivo
  que escriben se crea o cambia de una vez.
  Cada `path` es el vigilado unido al camino de la entrada, como en `walk`, y
  un directorio vigilado no cambia por lo que contiene. Vigilar termina cuando
  no queda ninguna copia del `Receiver`; un path que no existe es `NotFound`.
- `createDirectory` crea también los directorios padre que falten y no falla si
  el directorio ya existe. `remove` borra un archivo, un enlace o un directorio
  vacío; un directorio con contenido da `IsADirectory`, salvo con
  `recursive: true`, que lo borra con su contenido sin seguir enlaces.
- `open` con `Read` lee un archivo existente; `Write` lo crea o lo vacía;
  `Append` lo crea si falta y escribe al final; `CreateNew` falla con
  `AlreadyExists` si ya existe; `ReadWrite` lee y escribe uno existente.
- `readLine` devuelve la siguiente línea sin su `\n` ni `\r\n`, o `none` al
  final, y una de más de `limits.maxLineBytes` es `TooLarge`, como en 10.3;
  `read(max)` devuelve hasta `max` bytes, o `none` al final; `File.readText`
  lee el resto del archivo.
- Un `File` tiene un único dueño y no es `Copy`. Se cierra solo al abandonarse
  y sus escrituras pendientes se vuelcan entonces; los errores de ese cierre
  implícito se pierden. Cuando `main` termina, también se vuelca y se cierra el
  que solo retiene un ciclo inalcanzable (16.7 del lenguaje). Al terminar por
  `process.exit` o por un deadlock (`P0013`) se vuelca lo pendiente de todos los
  archivos abiertos, y el código de salida no cambia. A un disco se le espera lo
  que tarde, como al acabar `main`; a quien lee de una FIFO, mientras siga
  tomando: lo que en un segundo nadie toma se pierde. Lo que otra tarea escriba
  mientras el programa termina puede quedar o no. Con un pánico o una señal, el
  que ningún cleanup cierra no se vuelca.
  `close()` cierra en el momento y devuelve sus errores; `flush()` vuelca las
  escrituras pendientes sin cerrar. `writer()` y `reader()` entregan el archivo
  como stream de `std.io` (10.3), por ejemplo para redirigir la consola a él; el
  archivo se cierra con la última copia del stream.
- `FsError` no incluye paths ni contenido; `Host` reúne los demás fallos, con
  el número que el sistema les da, `errno`, o 0 si no da ninguno. `Display`
  escribe su número y el texto del sistema: `os error 28: No space left on
  device`; `Host(0)` es `host`.

Un `FileSystem` es un árbol de archivos con las operaciones de `std.fs`, de los
mismos nombres, sobre paths relativos a su cima con `/`: un directorio del
disco, archivos en memoria, los que el ejecutable lleva (`embed.files`, 14.27),
los de un archivo comprimido (`archive.Archive.files`, 14.36), la parte bajo un
directorio de otro, o varios en capas, como los archivos de un sitio sobre los
de su tema:

~~~tondo pseudocode
pub type FileSystem
pub fn disk(root: String = "."): FileSystem
pub fn memory(): FileSystem
pub fn overlay(layers: ...FileSystem): FileSystem
pub fn FileSystem.sub(self, directory: String): FileSystem
pub fn FileSystem.readText(self, path: String): String ! FsError
pub fn FileSystem.readBytes(self, path: String): Array[Byte] ! FsError
pub fn FileSystem.writeText(self, path: String, text: String): Unit ! FsError
pub fn FileSystem.writeBytes(self, path: String, data: Array[Byte]): Unit ! FsError
pub fn FileSystem.exists(self, path: String): Bool
pub fn FileSystem.list(self, path: String = ""): Array[String] ! FsError
pub fn FileSystem.metadata(self, path: String): Metadata ! FsError
pub fn FileSystem.walk(self, root: String = ""): Array[Entry] ! FsError
pub fn FileSystem.glob(self, pattern: String): Array[String] ! FsError
pub fn FileSystem.createDirectory(self, path: String): Unit ! FsError
pub fn FileSystem.remove(self, path: String, recursive: Bool = false): Unit ! FsError
pub fn FileSystem.directory(self): String?
pub fn FileSystem.tag(self, path: String): String?
~~~

- Sus copias lo comparten: lo que una escribe lo leen las demás. Un path que
  saldría de la cima, `../x`, es `InvalidName`. En un árbol del disco, un
  enlace relativo cuya resolución queda dentro de la cima se sigue; uno
  absoluto, aunque nombre un sitio de dentro, y uno que sale de la cima,
  aunque sea un paso, son `PermissionDenied`, al leer, listar, escribir o
  borrar. `sub` de un árbol del disco es el árbol del disco de ese
  directorio, abierto desde el primero: lo que está debajo no sale de él ni
  del árbol del que es parte.
- En memoria, los directorios de un archivo existen con él. Los archivos que el
  ejecutable lleva solo se leen: escribir en ellos es `PermissionDenied`.
- `overlay` lee un path de la primera capa que lo tiene, escribe en la
  primera, y lista lo que tienen todas, sin repetir nombres.
- `directory` es el directorio del disco que el árbol es, cuando lo es, para
  lo que entrega paths al sistema; `tag`, un resumen del contenido de un
  archivo que el ejecutable lleva, el `ETag` con que `std.http` lo sirve.
- `App.files` (14.24), `template.Set.addFiles` (14.31), `archive.create`
  (14.36) y las migraciones de `std.sql` toman un `FileSystem`.

### 10.6 Formato

`Display` es el protocolo mínimo estático usado por interpolación. Los tipos
intrínsecos lo implementan así:

- Enteros y `Byte`: decimal, con `-` para negativos.
- `Bool`: `true` o `false`.
- `Char` y `String`: su propio texto, sin comillas.
- Floats: la forma decimal más corta que vuelve a leerse como el mismo valor y
  que siempre se distingue de un entero: `1.0`, `0.1`, `1e-7`, `1e21`. Los
  valores especiales son `NaN`, `inf` y `-inf`.
- `Array` y `Deque`: `[a, b, c]`; `Map`: `[key: value, ...]` y `[:]` vacío;
  `Set`: `Set[a, b]`. Los elementos usan su propio `Display`.
- `T?`: `some(value)` o `none`, con el `Display` de `T`.
- `T ! E`: `ok(value)` o `err(error)`, con el `Display` de cada uno.
- Tuplas: `(a, b)`, con el `Display` de cada parte.
- Los enums de error de la stdlib: su variante en palabras, como `not found`.

La stdlib puede añadir formato controlado mediante `std.format`, pero:

- No introduce reflection general.
- No busca métodos por string.
- No consulta locale sin un valor explícito.
- No convierte console en motor de formato.
- No duplica interpolación con otra sintaxis.
- Distingue output humano de formatos machine-readable.

Una API de console recibe texto o bytes ya definidos por su contrato. La
decisión de añadir newline, separator, flushing o encoding pertenece a esa
operación y nunca es implícita por terminal.

`std.format` construye texto pieza a pieza sobre `Display`; unir un array es
`Array.join`:

~~~tondo pseudocode
pub type Builder
pub fn Builder(): Builder
pub fn Builder.add[T: Display](mut self, value: T)
pub fn Builder.addLine[T: Display](mut self, value: T)   // y un \n
pub fn Builder.isEmpty(self): Bool
pub fn Builder.text(self): String
~~~

El builder guarda las piezas y las une una sola vez, en `text()` o al mostrarlo
con su `Display`, que es ese mismo texto.

Un formato que el programa elige mientras corre, como el de una plantilla o
una configuración, se aplica con `apply`, que toma lo que una interpolación
lleva después de sus dos puntos (19.6 del lenguaje):

~~~tondo pseudocode
pub type FormatError = { message: String }
pub fn apply[T: Display](value: T, spec: String): String ! FormatError
~~~

`format.apply(price, ">10.2")` es `"{price:>10.2}"`. Como en la
interpolación, el tipo del valor, que el compilador conoce, decide qué
opciones admite: un entero las de un entero, un float las de un float y
cualquier otro valor las de su texto. Un formato que no se lee, o que no va
con el tipo, es un `FormatError` que dice lo que se puede escribir.

Los números, los porcentajes, las cantidades de dinero y las formas plurales
se escriben como los escribe cada idioma, con los datos de CLDR que tondo
lleva consigo; nunca con los del sistema, que musl y los contenedores no
tienen. `locale` es una etiqueta BCP 47, como `"es"` o `"de-CH"`; sin datos
para ella se usan los de su idioma, y sin ellos los del inglés:

~~~tondo pseudocode
pub fn number[T: Number + Display](value: T, locale: String = "en", decimals: Int? = none): String
pub fn percent[T: Number + Display](value: T, locale: String = "en", decimals: Int = 0): String
pub fn currency[T: Number + Display](amount: T, code: String, locale: String = "en"): String
pub enum Plural { Zero, One, Two, Few, Many, Other }
pub fn plural(count: Int, locale: String = "en"): Plural
~~~

- `number` escribe el número con los dígitos del idioma, sus separadores de
  grupos y de decimales y su signo menos: `1,234.5` en inglés, `1.234,5` en
  alemán, `12,34,567` en hindi. Agrupa solo cuando hay los dígitos que el
  idioma pide (`1234` en español, `12.345`). Con `decimals` redondea a esos
  decimales, la mitad al par, y completa con ceros; sin ellos escribe los que
  el valor tiene en su `Display`, sin notación científica.
- `percent` escribe la fracción como porcentaje: `percent(0.256)` es `26%`, y
  `26 %` en español.
- `currency` escribe la cantidad de la moneda `code` (ISO 4217, como `"EUR"`)
  con el símbolo que el idioma usa para ella y los decimales que la moneda
  tiene, redondeados la mitad al par: `currency(1234.5, "EUR", "es")` es
  `1234,50 €`, y `currency(1234.5, "JPY", "ja")` es `￥1,234`. Un símbolo de
  letras queda separado de los dígitos: `CHF 9.99`.
- `plural` da la forma plural de CLDR que toma una cantidad entera: en inglés
  `1` es `One` y `2` es `Other`; en ruso `2` es `Few` y `5` es `Many`. Su
  `Display` es la palabra de CLDR, `one` o `few`, que puede nombrar los
  mensajes de cada forma.

---

## 11. Determinismo, orden y coste

### 11.1 Determinismo funcional

Una función core produce el mismo resultado para los mismos valores y la misma
versión estándar. No consulta:

- Reloj.
- Entorno.
- Filesystem.
- Red.
- Entropía.
- Orden de threads.
- Locale.

Un módulo hosted expone sus observaciones como efecto explícito. La
nondeterminación inevitable no puede contaminar una API core.

### 11.2 Orden observable

Toda API que produzca varios elementos define uno:

- Orden canónico concreto.
- Orden de inserción.
- Orden de entrada.
- Orden del pipeline.
- Orden deliberadamente no especificado.

No hereda accidentalmente el orden de un hash table, directorio, scheduler o
API del sistema.

Cuando el orden no pueda ser portable, la documentación lo declara y las suites
de conformidad no exigen uno ficticio. Una API que necesite reproducibilidad
ofrece una operación canónica explícita o devuelve datos que el caller pueda
ordenar sin pérdida.

### 11.3 Igualdad y hashing

La igualdad sigue el lenguaje. Un hash interno puede utilizar seed o layout no
observable, pero:

- No cambia igualdad.
- No cambia el orden normativo de Map o Set.
- No se serializa como identidad estable.
- No aparece en diagnósticos reproducibles.

Una API de hashing público debe especificar algoritmo, versión y bytes exactos;
no reutiliza el hash interno de colecciones.

### 11.4 Complejidad y allocation

Cada operación publica, cuando sea material:

- Complejidad temporal.
- Memoria adicional.
- Si reserva o puede reutilizar storage.
- Si puede activar COW.
- Si materializa una secuencia.
- Si realiza I/O.
- Si espera.
- Si su coste depende de bytes, scalars, elementos o profundidad.

Una garantía utiliza worst-case, amortizada o esperada de forma explícita. No
se degrada en una minor compatible.

Las APIs evitan allocation obligatoria cuando un préstamo o resultado opaco
estático conserva la ergonomía. Tampoco exponen buffers internos de forma que
rompa COW, ownership o seguridad.

Una API de transformación ofrece una ruta de streaming o escritura sobre
`std.io.Writer` cuando materializar el resultado completo no es inherente al
contrato. La operación cómoda que devuelve `Array[Byte]` puede existir además, pero se
define como collector de la misma máquina semántica y no como una implementación
divergente.

### 11.5 Límites

Toda operación sobre input no confiable define:

- Validación.
- Overflow.
- Profundidad o tamaño máximo cuando exista.
- Comportamiento ante agotamiento.
- Presupuesto de output.

Un límite de implementación configurable no se convierte en semántica portable
salvo que la API lo publique.

### 11.6 Implementación de referencia y kernels optimizados

Toda familia crítica de bytes, texto, parsing, hashing o codecs mantiene:

1. una implementación escalar sencilla que actúa como oracle ejecutable;
2. properties y vectores que comparan cualquier ruta optimizada con ese oracle;
3. kernels especializados cuando la evidencia demuestra beneficio; y
4. un fallback portable con exactamente los mismos observables.

Se permiten SIMD, operaciones de palabra ancha, lookup tables, vectorización
automática, specialization, monomorfización y target multiversioning. La
selección de kernel puede depender de arquitectura y CPU disponible, pero nunca
cambia aceptación, resultado, error, orden, overflow ni consumo visible. No
forma parte del API y se realiza como máximo una vez por unidad apropiada, no en
cada byte del hot path.

Un kernel nativo se encapsula en una unidad privilegiada fijada cuando requiere
instrucciones o layout no expresables en Tondo seguro. La ruta escalar continúa
siendo obligatoria para portabilidad, pruebas diferenciales y targets sin esa
instrucción.

### 11.7 Presupuestos de rendimiento

“Rápido” no se acredita con una impresión ni con un único throughput. Cada
módulo crítico publica workloads representativos y gates para:

- throughput y latencia, incluida cola cuando sea material;
- allocations por operación y bytes asignados;
- memoria pico y crecimiento con el input;
- coste de startup y primera llamada;
- tamaño de código o artefacto;
- tiempo de compilación añadido por generadores y monomorfización; y
- comportamiento de inputs pequeños, medianos, grandes y adversarios.

Los benchmarks registran hardware, OS, target, backend, perfil, toolchain, flags,
corpus, revisión de fuente y varianza. El coordinador machine-readable de S1A
mantiene una fila por owner: una fila capturada solo puede declarar las
dimensiones observadas y una fila diferida debe justificar por qué aún no existe
una identidad de hot path revisada. Una optimización se acepta solo con tests de
equivalencia y sin una regresión material no justificada en otra dimensión
publicada. Los números concretos pertenecen al contrato de cada módulo y al
tracker; esta arquitectura no inventa un umbral universal.

---

## 12. Frontera de implementación

### 12.1 Tondo primero

Las operaciones portables se implementan en Tondo siempre que el lenguaje pueda
expresarlas con seguridad y coste razonable. No se duplican en Rust o en el
backend nativo por comodidad.

Pueden ser privilegiadas:

- Acceso a host.
- Primitivas que requieren layout o instrucciones del target.
- Integración con el scheduler.
- Construcción de tipos opacos nativos.
- Operaciones intrínsecas ya declaradas por el lenguaje.

Con las llamadas del sistema de `std.os` (14.45), el acceso a host deja de
necesitar el runtime: lo que hoy hace en Rust, abrir y leer un descriptor o
esperar con `epoll`, puede escribirse en Tondo sobre ellas. Moverlo es un
cambio de cada módulo, con su propia prueba de coste.

### 12.2 Unidades privilegiadas

Una unidad privilegiada:

- Tiene identidad y hash exactos.
- Declara compiler, target, perfil y capabilities.
- Publica bindings con firma y contrato de seguridad fijados.
- No puede ser seleccionada por un nombre de fuente arbitrario.
- No añade una ABI FFI pública.
- No expone handles raw a código seguro.
- Se admite antes de ejecutar código de usuario.

La firma Tondo es la frontera normativa. El binding no puede aceptar más valores,
devolver otra shape ni convertir un error host en éxito.

### 12.3 Código seguro

Toda API estándar es segura salvo `unsafe fn` explícita. Que su implementación
interna utilice `Pointer`, syscalls o código nativo no traslada precondiciones al
caller.

Un wrapper seguro:

- Valida tamaños, índices, encoding y estado del handle.
- Mantiene roots correctos durante llamadas y suspensión.
- Evita aliasing o lifetime inválidos.
- Traduce fallos recuperables al error nominal publicado.
- Conserva pánicos y cleanup según el lenguaje.

### 12.4 Paridad entre backends

La VM es el oracle inicial. Un backend nativo:

- Consume el mismo MIR verificado.
- Implementa la misma interfaz estándar.
- Produce los mismos valores, errores, pánicos, output y orden normativo.
- Puede diferir en rendimiento, layout, estrategia de memoria y detalles
  expresamente no observables.

Una optimización no autoriza una segunda semántica de stdlib.

### 12.5 Inputs no confiables y secretos

Todo dato procedente de filesystem, environment, console, proceso o cualquier
otro host se trata como no confiable. Una API estándar:

- Valida longitudes, encoding, discriminantes y estado antes de construir un
  valor seguro.
- No interpreta texto como shell, glob, regex, path o formato salvo una
  operación que lo nombre explícitamente.
- No sigue enlaces, canonicaliza o afirma atomicidad de filesystem por
  accidente.
- No convierte una comprobación previa en garantía contra TOCTOU.
- No incluye automáticamente environment, argumentos, contenido de archivo o
  output de proceso dentro de errors o diagnostics.
- No intenta detectar o redactar secretos heurísticamente.
- No transmite datos por red ni los sube como telemetría.

Una API que deba conservar o mostrar datos sensibles hace visible esa decisión
al caller. La capability permite alcanzar la frontera del host; no rebaja estas
obligaciones.

### 12.6 Código generado y specialization

Los providers estándar de `derive` y los generadores de schema son parte de la
distribución fijada. Producen código Tondo ordinario y especializado:

- acceso directo a fields y variants conocidos;
- loops y validaciones concretos para el tipo;
- llamadas estáticas a traits;
- constantes y tablas derivables en build time; y
- fast paths que el optimizador puede inlinear o eliminar.

No pueden introducir lookup por nombre en runtime, un registro global de tipos,
boxing universal ni un árbol dinámico intermedio cuando el caller solicita un
tipo estático. Un backend puede optimizar el resultado como código manual y debe
conservar una expansión inspeccionable para diagnostics y tooling.

---

## 13. Distribución reproducible

### 13.1 Contenido de una distribución

Una distribución estándar completa contiene, de forma cerrada:

1. Versión y PackageId.
2. Matriz de ediciones, targets, perfiles y capabilities soportados.
3. Fuentes Tondo portables.
4. Source sets estándar.
5. Interfaces canónicas.
6. Unidades privilegiadas y sus descriptores.
7. Hashes de cada componente.
8. API hash público.
9. Manifest de conformidad aplicable.
10. Documentación normativa, ejemplos verificables y enlaces a aceptación runtime.
11. Providers `derive`, programas meta y schemas de inputs/outputs.
12. Oracles escalares, vectores de interoperabilidad y corpus de benchmarks.
13. Descriptor canónico `tondo-standard-descriptor-0.1/1` que une runtime,
    companion meta, providers, hashes y límites.

No depende de archivos instalados fuera de su manifest lógico.

### 13.2 Selección por el plan

El manifiesto selecciona una identidad estándar exacta y el lockfile fija sus
bytes. La stdlib:

- No aparece como dependencia de usuario ordinaria.
- No se resuelve por directorio actual.
- No se busca en variables de entorno.
- No se descarga durante compilación.
- No cambia por orden del `PATH`.
- No se sustituye por una copia “compatible” sin cambiar el plan.

### 13.3 Hashes

La distribución utiliza SHA-256 lowercase. Como mínimo se fijan:

- Hash de contenido completo.
- Hash de interfaz pública.
- Hash de cada fuente.
- Hash de cada unidad privilegiada.
- Hash de cada input generado, si existiera.
- Hash de cada provider o programa meta.
- Hash de cada expansión y output generado que forme parte de la distribución.

El hash de contenido cambia ante cualquier byte. El API hash cambia solo ante
la interfaz pública canónica y sus contratos versionados. Cambiar implementación
privada conserva el API hash cuando no cambia ningún observable, pero cambia el
content hash.

### 13.4 Canonicalización

Listas, maps y sets serializados se ordenan por su identidad canónica. Los
formatos:

- Son UTF-8.
- Declaran versión.
- Rechazan campos desconocidos.
- No incluyen timestamps, paths físicos, PID ni orden de lectura.
- Conservan bytes exactos de source y unidades.

Con las mismas entradas declaradas, el toolchain produce el mismo plan,
interfaces y artefactos o el mismo error.

### 13.5 Confianza e integridad

STD-0.1 utiliza hashes de integridad y una instalación de toolchain confiable.
No define todavía firma criptográfica ni transparencia de paquetes. La ausencia
de firma no permite omitir la verificación de hash.

### 13.6 Release inmutable

Una versión publicada es inmutable. Una corrección produce una versión nueva.
No existe `latest`, canal mutable ni reemplazo in-place dentro de un lockfile.

---

## 14. Catálogo cerrado de STD-0.1

STD-0.1 puede publicar únicamente las siguientes superficies. Añadir otra exige
actualizar esta especificación y el tracker antes de implementar.

| Superficie | Clase | Capability | Edición mínima | Responsabilidad |
|---|---|---|---:|---|
| Métodos de tipos intrínsecos | Core | — | 0.1 | Option, Result, String, Array, Map, Set, Range e Iterator |
| `std.io` | Core | — | 0.1 | Protocolos de lectura/escritura, buffers, EOF, partial I/O y errores portables |
| `std.math` | Core | — | 0.1 | Matemática escalar portable y semántica IEEE nombrada, enteros de cualquier tamaño y decimales exactos |
| `std.format` | Core | — | 0.1 | Texto sobre `Display`, formatos elegidos en ejecución, y números y plurales de cada idioma |
| `std.serialization` | Core | — | 0.1 | Protocolo común de encode/decode cuando exista un segundo formato (14.7) |
| `std.reflect` | Core | — | 0.1 | Metadata de tipos retenida explícitamente, sin inspección dinámica de valores |
| `std.meta` | Build-only | — | 0.1 | Modelo semántico inmutable, requests y emisión para providers/generators |
| `std.encoding` | Core | — | 0.1 | Encodings binario-texto, incluidos Base64 y hexadecimal, con APIs materializadas y streaming |
| `std.json` | Core | — | 0.1 | JSON RFC 8259: encode/decode tipados, eventos, `Value` dinámico, JCS y `Raw` |
| `std.messagepack` | Core | — | 0.1 | MessagePack tipado, streaming y árbol dinámico explícito |
| `std.protobuf` | Core | — | 0.1 | Protocol Buffers: mensajes de records y enums anotados, proto2 y proto3, tipos de Google |
| `std.yaml` | Core | — | 0.1 | YAML seguro, tipado y streaming sobre `std.serialization`, con límites explícitos |
| `std.toml` | Core | — | 0.1 | TOML tipado y árbol dinámico explícito, preservando errores con spans |
| `std.cbor` | Core | — | 0.1 | CBOR tipado, streaming y modo determinista explícito |
| `std.time` | Core + gated | `clock` monotónico; `civil-clock` para reloj de pared y anclas | 0.1 | Time-base monotónico, calendario civil y zonas horarias versionadas |
| `std.path` | Core | — | 0.1 | Operaciones léxicas sobre paths `String` y patrones glob |
| `std.regex` | Core | — | 0.1 | Expresiones regulares Unicode con complejidad y límites declarados |
| `std.csv` | Core | — | 0.1 | CSV RFC 4180 materializado y en streaming |
| `std.hash` | Core | — | 0.1 | Digests MD5, SHA-1 y SHA-2, HMAC, por partes, y hashes no criptográficos |
| `std.crypto` | Core | — | 0.1 | Secretos en tiempo constante, contraseñas, derivación de claves, sellado, firmas, y claves y certificados PEM |
| `std.validate` | Core | — | 0.1 | Reglas de los campos de un tipo, que comprueban la lectura de cualquier formato, la línea de comandos y MCP |
| `std.archive` | Hosted | — | 0.1 | zip, tar, tar.gz y tar.zst: leer, escribir y extraer |
| `std.image` | Hosted | — | 0.1 | PNG, JPEG, GIF y WebP: leer, cambiar el tamaño, recortar, girar, filtrar y escribir |
| `std.acme` | Capability-gated | `network` | 0.1 | Certificados de una autoridad ACME, como Let's Encrypt, que un servidor obtiene y renueva solo |
| `std.graphql` | Core | — | 0.1 | Servidores de GraphQL hechos de los tipos del programa, con introspección |
| `std.sql` | Capability-gated | `network` para PostgreSQL y MySQL | 0.1 | SQLite, PostgreSQL y MySQL: consultas literales con parámetros, filas en los tipos del programa, transacciones, migraciones, un pool y `use` alrededor de cada sentencia |
| `std.http` | Capability-gated | `network` | 0.1 | Cliente y servidor HTTP/1.1 y HTTP/2 con TLS, cuerpos en streaming, multipart, archivos con rangos, Server-Sent Events, WebSockets, CORS y parada que drena |
| `std.grpc` | Capability-gated | `network` | 0.1 | Servidores y clientes de gRPC de los `service` de los archivos `.proto`, con streaming, metadata, plazos, status, compresión, interceptores, health, reflexión y balanceo; los servidores responden también a gRPC-Web y Connect |
| `std.random` | Core + gated | `entropy` para sembrar desde el sistema | 0.1 | Generadores pseudoaleatorios sembrados, mezcla, elección y bytes de entropía |
| `std.uuid` | Core + gated | `entropy` y/o `civil-clock` para generación | 0.1 | UUID, parsing, formatting y generadores explícitos por versión |
| `std.collections` | Core | — | 0.1 | `CollectionError`, el error de las operaciones de las colecciones que fallan por sus argumentos; sus métodos están en el preludio |
| `std.sync` | Core + gated | `threads` para operaciones cross-thread | 0.1 | Mutex, rwlock, condición, semáforo, once, barrier, atomics y colecciones compartidas linealizables |
| `std.executor` | Core + gated | `threads` para pools bloqueantes | 0.1 | Pools acotados, actores y bridge de trabajo bloqueante sobre las tareas del lenguaje |
| `std.log` | Core | — | 0.1 | Eventos estructurados con niveles, en texto o JSON, sobre un `io.Writer` |
| `std.diagnostics` | Core | — | 0.1 | Contadores y gauges del programa, que `tondo counters` muestra |
| `std.profile` | Core | — | 0.1 | Perfiles que el programa hace de sí mismo, en el formato de pprof, y labels que los dividen |
| `std.embed` | Core | — | 0.1 | Archivos del paquete leídos al compilar y guardados en el ejecutable |
| `std.url` | Core | — | 0.1 | URLs y referencias relativas de RFC 3986: sus partes, su resolución y su query |
| `std.xml` | Core | — | 0.1 | XML tipado sobre `std.serialization`, con atributos y texto por anotaciones, y un árbol dinámico |
| `std.template` | Core | — | 0.1 | Plantillas de texto y HTML con expresiones de Tondo: compiladas y tipadas, o cargadas en ejecución, con escape por contexto |
| `std.cli` | Core | — | 0.1 | La línea de comandos leída en los tipos del programa, con su ayuda, y estilos, tablas, progreso y preguntas en la terminal |
| `std.mcp` | Core | — | 0.1 | Servidores del Model Context Protocol desde los métodos de un valor, por stdio o por HTTP |
| `std.gzip` | Core | — | 0.1 | gzip (RFC 1952): bytes y streams comprimidos y descomprimidos |
| `std.zstd` | Core | — | 0.1 | Zstandard (RFC 8878): bytes y streams comprimidos y descomprimidos |
| `std.console` | Capability-gated | `console` | 0.1 | stdin, stdout, stderr, texto, bytes y flushing |
| `std.env` | Hosted | — | 0.1 | Argumentos, entorno, directorio de trabajo, directorios del usuario y lo que se compiló |
| `std.fs` | Hosted | — | 0.1 | Filesystem, metadata, permisos, enlaces, archivos, recorridos, glob, temporales, cambios vigilados y árboles de archivos |
| `std.process` | Capability-gated | `process` | 0.1 | Planes, procesos, pipes, status, output y cancelación |
| `std.net` | Capability-gated | `network` | 0.1 | Direcciones, DNS, sockets, streams, datagrams y frontera TLS |
| `std.testing` | Test-only | ninguna implícita | 0.1 | Control sellado y helpers portables del runner |

### 14.1 Reglas del catálogo

- No existe un módulo importable `std.core`; los nombres intrínsecos continúan
  en el prelude del lenguaje.
- `Array[Byte]` es la forma común de los datos binarios; ningún módulo define
  otro tipo binario.
- `std.io` posee los protocolos y errores compartidos; los handles concretos y
  sus efectos pertenecen a módulos capability-gated.
- `std.path` no toca el filesystem.
- `std.time.Duration` es usable sin `clock`; consultar tiempo o esperar
  contra un proveedor requiere `clock`.
- El calendario civil, parsing y aritmética son core cuando el target ha
  seleccionado el bundle de zonas versionado. Consultar la hora de pared
  requiere la capability separada `civil-clock`; relacionarla con un
  `Instant` requiere además `clock`.
- `std.console` no es un alias de `std.format`.
- `std.serialization` es el único owner de los traits estructurales compartidos;
  no existe un facade universal `std.codec` que oculte el formato.
- `std.reflect` describe tipos y nunca es dependencia de los codecs tipados.
- `std.meta` solo existe para programas del target `tondo-meta` y no concede
  capabilities de host.
- `std.protobuf` es un formato binario con su propio trait, `Message`, que el
  compilador implementa campo a campo con el tipo exacto de cada uno.
- `std.encoding`, `std.yaml`, `std.toml` y `std.cbor` reutilizan `std.io` y
  `std.serialization`; no introducen otro facade universal ni árboles
  heterogéneos compartidos entre formatos.
- `std.sync` y `std.executor` reutilizan las tareas, el ownership y el modelo de
  memoria del lenguaje; ninguna API crea tareas desligadas ni un tipo de future.
- `std.time` separa estrictamente el reloj monotónico del calendario civil. El
  time-base de `Duration`, `Instant`, timers y deadlines pertenece a STD-0.1A;
  los tipos civiles y los datos de zona horaria versionados pertenecen al
  contrato B0 de STD-0.1B, nunca a una consulta ambiental durante compilación.
  `civil-clock` es una capability distinta de `clock`: la primera habilita
  lecturas de pared y la segunda el proveedor monotónico y las anclas que
  relacionan ambos dominios.
- `std.net` no concede red por import: cada target debe seleccionar `network` y
  cada operación conserva I/O, timeout y cancelación en su firma.
- `std.uuid` separa representación y parsing core de cualquier generador que
  requiera `entropy` o `civil-clock`; v7 nunca usa el `clock` monotónico como
  sustituto del reloj UTC.
- `std.log` escribe sobre un `io.Writer` explícito; no existe logger global.
- Los argumentos del programa se obtienen mediante `std.env.args()`.
- `std.env` no lee el entorno durante la compilación.
- `std.embed` lee archivos del paquete durante la compilación, nunca al
  ejecutar, y no concede acceso al filesystem.
- `std.testing` solo existe en source sets de test y no forma parte de producción.
- Streams, canales, red y sincronización solo aparecen bajo sus propietarios
  canónicos; ningún módulo existente los introduce indirectamente.

### 14.2 Estado del borrador

El catálogo y sus propietarios son normativos. Las declaraciones exhaustivas de
las veintinueve superficies permanecen pendientes, salvo el núcleo sellado que
`TONDO_TESTING_SPEC.md` ya fija para `std.testing`, `std.time` y `std.env`.
No existe un contrato bootstrap separado: el corpus consume siempre este
borrador.

La implementación usa dos gates internos sin crear versiones distintas:

- **STD-0.1A / S1A** cierra intrinsics, `std.io`, `std.math`,
  `std.format`, `std.serialization`, `std.reflect`, `std.meta`, `std.json`,
  `std.messagepack`, `std.protobuf`, el sustrato monotónico de `std.time`,
  `std.path`, `std.console`, `std.env`, `std.fs`, `std.process` y
  `std.testing`. Es el corpus mínimo que debe existir antes del backend nativo.
- **STD-0.1B / S1** completa el contrato e implementación de `std.encoding`,
  `std.yaml`, `std.toml`,
  `std.cbor`, calendario civil y zonas de `std.time`, `std.regex`, `std.uuid`,
  `std.sync`, `std.executor`, `std.log` y `std.net` sobre el backend nativo.

S1A no es una release ni permite publicar una stdlib incompleta como 0.1.0.
Todos los módulos de ambas fases comparten una distribución, PackageId y
política de compatibilidad; Gate S1 fija sus hashes finales.

### 14.3 `std.time`

`std.time` mide intervalos, espera, lee la fecha y hora UTC y la muestra en las
zonas horarias:

~~~tondo
import std.time

let started = time.now()
time.sleep(time.milliseconds(250))
console.println("took {started.elapsed()}")       // took 250.1ms
console.println("now {time.utcNow()}")            // now 2026-10-22T06:38:28.5Z
~~~

#### 14.3.1 Duraciones

`Duration` es un intervalo con signo, en nanosegundos, del mismo rango que
`Int`. Es `Copy`, `Equatable` y `Key`.

~~~tondo pseudocode
pub type Duration
pub const Duration.Zero: Duration                 // 0s

pub fn nanoseconds(count: Int): Duration
pub fn microseconds(count: Int): Duration
pub fn milliseconds(count: Int): Duration
pub fn seconds(count: Int): Duration
pub fn minutes(count: Int): Duration
pub fn hours(count: Int): Duration

pub fn Duration.nanoseconds(self): Int
pub fn Duration.microseconds(self): Int
pub fn Duration.milliseconds(self): Int
pub fn Duration.seconds(self): Int
pub fn Duration.minutes(self): Int
pub fn Duration.hours(self): Int
impl Additive for Duration                 // a + b, a - b, durations.sum()
pub fn Duration.multiply(self, factor: Int): Duration
pub fn Duration.isZero(self): Bool
pub fn Duration.isNegative(self): Bool
pub fn Duration.isLessThan(self, other: Duration): Bool
pub fn parseDuration(text: String): Duration ! TimeError
~~~

- Los constructores multiplican por un factor exacto; las lecturas dividen y
  truncan hacia cero. Un resultado que no cabe produce el pánico `P0005`, como
  la aritmética de `Int`.
- `Duration`, `Instant`, `DateTime` y `ZonedDateTime` implementan `Ordered`,
  así que se comparan con `<`, `<=`, `>` y `>=` (17.8 del lenguaje): la más
  corta, y lo anterior, primero; dos `ZonedDateTime` por el instante que
  nombran, en cualquier zona.
- `Display` usa la forma de Go: `1h2m3.5s`, `1.5s`, `250ms`, `1.5µs`, `42ns`,
  `0s`, con `-` delante de una duración negativa.
- `parseDuration` lee esa forma, como `ParseDuration` de Go: un signo opcional y
  números, con fracción o sin ella, cada uno con su unidad, `ns`, `us`, `µs`,
  `ms`, `s`, `m` o `h`: `1h30m`, `1.5s`, `-250ms`; `0` va sin unidad. Otro
  texto, o una duración que no cabe, es `TimeError.InvalidDuration`.

#### 14.3.2 Instantes

~~~tondo pseudocode
pub type Instant

pub fn now(): Instant
pub fn Instant.elapsed(self): Duration
pub fn Instant.since(self, earlier: Instant): Duration
pub fn Instant.add(self, delta: Duration): Instant
~~~

`now` lee un reloj monótono: sus instantes nunca retroceden, aunque cambie la
hora del sistema, y no significan una fecha. `elapsed` es `now().since(self)`;
`since` da la diferencia con signo. Un `Instant` es `Copy`, `Equatable` y
`Key`, pero no tiene `Display`. Un resultado que no cabe produce `P0005`.

#### 14.3.3 Esperas

~~~tondo pseudocode
pub fn sleep(delay: Duration)
~~~

`sleep` detiene la tarea, no el thread, al menos `delay`, y es una operación de
`select` (11.14 del lenguaje); un retraso cero o negativo no espera. Los
timeouts de `wait`, `receive` y `select` reciben también un `Duration`.

Un bloque `within` (11.17 del lenguaje) pone un plazo a lo que ejecuta. Su
error, y lo que se lee del plazo actual:

~~~tondo pseudocode
pub type TimedOut = {
    limit: Duration
}

pub fn deadline(): Instant?
pub fn remaining(): Duration?
~~~

- `TimedOut` es el error de un `within` cuyo plazo venció; `limit` es el plazo
  que se le dio. `Display` dice `timed out after 2s`.
- `deadline` es el instante en que vence el plazo de la tarea, el más cercano
  de los `within` que la contienen, o `none` sin plazo. `remaining` es lo que
  falta hasta él, cero si ya venció.
- El cliente de `std.http` y las operaciones de red usan el plazo como límite
  de cada espera, y un protocolo que sabe llevarlo al otro lado, como gRPC con
  `grpc-timeout`, lo envía.

#### 14.3.4 Fecha y hora UTC

~~~tondo pseudocode
pub type DateTime = {
    year: Int
    month: Int
    day: Int
    hour: Int
    minute: Int
    second: Int
    nanosecond: Int
}

pub enum TimeError { InvalidDateTime, InvalidDuration, UnknownZone }

pub fn utcNow(): DateTime
pub fn unixTime(): Duration
pub fn utc(sinceEpoch: Duration): DateTime
pub fn parseDateTime(text: String, pattern: String? = none, locale: String = "en"): DateTime ! TimeError
pub fn DateTime.sinceEpoch(self): Duration
~~~

`utcNow` y `unixTime` leen el reloj del sistema, que puede retroceder si
alguien lo ajusta; para medir intervalos se usa `now`. `unixTime` es el tiempo
desde `1970-01-01T00:00:00Z` y `utc` convierte uno de esos tiempos a fecha, en
el calendario gregoriano y sin segundos intercalares. `Display` de `DateTime`
es RFC 3339 en UTC, con la fracción solo cuando no es cero y sin ceros finales:
`2026-10-22T06:38:28Z`, `2026-10-22T06:38:28.5Z`. `sinceEpoch` es la
inversa de `utc`.

`parseDateTime` lee ISO 8601 en la forma extendida de RFC 3339 y la devuelve en
UTC: una fecha `2026-10-22`, que es su medianoche, o una fecha con hora
separada por `T`, `t` o un espacio, `HH:MM` con `:SS` y una fracción
opcionales, y una zona opcional: `Z`, `z`, `+HH:MM`, `+HHMM`, `+HH` o su
negativa; sin zona, la hora es UTC. Una fracción de más de nueve dígitos se
trunca. Un texto con otra forma, una fecha o una hora que no existe, el segundo
60 o un año fuera de 1678–2261, los que caben en un `Duration`, dan
`TimeError.InvalidDateTime`:

~~~tondo
let date = time.parseDateTime("2026-10-22 08:38:28.5+02:00")?
console.println("{date}")                         // 2026-10-22T06:38:28.5Z
let later = time.utc(date.sinceEpoch().add(time.hours(1)))
~~~

Con `pattern`, `parseDateTime` lee otras formas (14.3.5).

#### 14.3.5 Zonas horarias y formato

Una `Zone` es una zona horaria: los offsets respecto a UTC que han tenido sus
relojes a lo largo de los años. Un `ZonedDateTime` es la fecha y hora que
marcan en un momento:

~~~tondo
let madrid = time.zone("Europe/Madrid")?
let now = time.utcNow().inZone(madrid)
console.println("{now}")                                  // 2026-10-29T13:05:00+01:00
console.println(now.format("%d/%m/%Y %H:%M %Z"))          // 29/10/2026 13:05 CET
let opening = madrid.at(year: 2026, month: 3, day: 29, hour: 2, minute: 30)?
console.println("{opening}")                              // 2026-03-29T03:30:00+02:00
let posted = time.parseZoned("2026-10-22 08:30", madrid)?
console.println("{posted.utc()}")                         // 2026-10-22T06:30:00Z
console.println(now.format("%-d de %B de %Y", locale: "es"))  // 29 de octubre de 2026
let modified = time.parseDateTime("Thu, 29 Oct 2026 12:05:00 GMT", pattern: "%a, %d %b %Y %T %Z")?
let written = time.parseZoned("29/10/2026", madrid, pattern: "%d/%m/%Y")?
~~~

La superficie es:

~~~tondo pseudocode
pub type Zone
pub type ZonedDateTime = {
    year: Int
    month: Int
    day: Int
    hour: Int
    minute: Int
    second: Int
    nanosecond: Int
    offset: Duration
    zone: Zone
}

pub fn zone(name: String): Zone ! TimeError
pub fn localZone(): Zone
pub fn utcZone(): Zone
pub fn fixedZone(offset: Duration): Zone
pub fn Zone.name(self): String
pub fn Zone.at(self, year: Int, month: Int, day: Int, hour: Int = 0, minute: Int = 0,
    second: Int = 0, nanosecond: Int = 0): ZonedDateTime ! TimeError
pub fn DateTime.inZone(self, place: Zone): ZonedDateTime
pub fn ZonedDateTime.utc(self): DateTime
pub fn localNow(): ZonedDateTime
pub fn parseZoned(text: String, zone: Zone, pattern: String? = none, locale: String = "en"):
    ZonedDateTime ! TimeError
pub fn DateTime.format(self, pattern: String, locale: String = "en"): String
pub fn ZonedDateTime.format(self, pattern: String, locale: String = "en"): String
~~~

- Las zonas son las de la base de datos tz de IANA: `Europe/Madrid`,
  `America/New_York`, `UTC` y los nombres antiguos que la base mantiene, como
  `US/Eastern`. Se leen de la base del sistema (`TZDIR`, o
  `/usr/share/zoneinfo`), que se actualiza con él, y la que no está, o todas
  donde no hay base, como en un contenedor vacío, de la versión que trae
  `tondo`, que solo lleva el ejecutable que usa zonas. Con
  `TONDO_ZONES=builtin` se leen siempre de la de `tondo`, y el programa da la
  misma hora en cualquier máquina. Un nombre que no está en ninguna es
  `TimeError.UnknownZone`.
- `localZone` es la zona que nombra `TZ` o, sin ella, la de `/etc/localtime`, y
  `UTC` si ninguna se encuentra. `fixedZone` es una zona que tiene siempre ese
  offset, y su nombre es el offset: `+05:30`. Una `Zone` es `Equatable` y
  `Key` por su nombre, y `Display` lo escribe.
- `inZone` da la fecha y hora que marcan los relojes de la zona en ese
  momento, con el `offset` que tenían. `utc` es la inversa: resta el `offset`
  del registro. `localNow` es `utcNow().inZone(localZone())`.
- `at` da el momento en que los relojes de la zona marcan esa fecha y hora.
  Una hora que no llega a marcarse, porque los relojes se adelantan, se mueve
  lo que se adelantaron: las 2:30 del día del cambio al horario de verano en
  Madrid son las 3:30. Una hora que se marca dos veces, porque se atrasan, es la
  primera. Una fecha u hora que no existe, como el 30 de febrero, es
  `TimeError.InvalidDateTime`.
- `parseZoned` lee lo que lee `parseDateTime`. Un texto sin offset es la hora
  de los relojes de `zone`, como en `at`. Uno con offset lo conserva: su zona es
  `zone` si en ese momento tenía ese offset, o `fixedZone` del offset si no,
  como `ParseInLocation` de Go.
- `Display` de `ZonedDateTime` es RFC 3339 con su offset,
  `2026-10-29T13:05:00+01:00`, o con `Z` si el offset es cero. Se serializa
  así, y al leerse conserva el offset con `fixedZone`.
- `format` escribe la fecha con un patrón de `strftime`, el de C, Python y
  Rust. `-` tras `%` quita el relleno de un número: `%-d` es `5`. Los nombres
  van en el idioma de `locale` (más abajo).

  | Directiva | Escribe |
  |---|---|
  | `%Y`, `%y` | el año, `2026`, y sus dos últimas cifras, `26` |
  | `%m`, `%B`, `%b` | el mes, `03`, `March` y `Mar` |
  | `%OB` | el nombre del mes suelto, sin día: en ruso `октябрь`, donde `%B` da `октября` |
  | `%d`, `%e` | el día, `05`, y con espacio, ` 5` |
  | `%j` | el día del año, `064` |
  | `%A`, `%a` | el día de la semana, `Thursday` y `Thu` |
  | `%u`, `%w` | el número del día de la semana, de `1` el lunes a `7`, y de `0` el domingo a `6` |
  | `%V`, `%G`, `%g` | la semana de ISO 8601, `44`, y su año, `2026` y `26`, que cerca del 1 de enero puede ser el de antes o el de después |
  | `%U`, `%W` | la semana del año, `00` antes de su primer domingo o lunes |
  | `%H`, `%I`, `%p` | la hora, `14`, en doce horas, `02`, y `AM` o `PM` |
  | `%M`, `%S` | el minuto y el segundo |
  | `%3f`, `%6f`, `%9f` | la fracción del segundo en milisegundos, microsegundos o nanosegundos |
  | `%z`, `%:z` | el offset, `+0100` y `+01:00` |
  | `%Z` | la abreviatura de la zona, `CET`, o su offset si no tiene; `UTC` en un `DateTime` |
  | `%s` | los segundos desde 1970 |
  | `%F`, `%T` | `%Y-%m-%d` y `%H:%M:%S` |
  | `%%` | `%` |

  Un patrón literal con otra directiva es un error de compilación que dice las
  que hay; uno que se calcula la escribe tal cual.
- `locale` es una etiqueta BCP 47, como `es`, `pt-BR` o `de-AT`, y da en ese
  idioma los nombres de `%B`, `%OB`, `%b`, `%A`, `%a` y `%p`: los de CLDR, que
  trae `tondo` y solo lleva el ejecutable que los usa. Una etiqueta sin datos
  propios usa los de su idioma, `es-MX` los de `es`, y una cuyo idioma no está,
  los de inglés; si es literal, eso es un error de compilación. El idioma es
  siempre el que se pasa, nunca el del sistema: un programa que quiere ese pasa
  el de `LANG`. El orden de las partes lo da el patrón, no el idioma.
- Con `pattern`, `parseDateTime` y `parseZoned` leen un texto que es entero de
  esa forma, con las directivas de `format`:
  - un número puede tener menos cifras que las que escribe `format`, como
    `5/3/2026` con `%d/%m/%Y`, y `%y` es un año de 1969 a 2068;
  - un nombre se lee en el idioma de `locale`, sin distinguir mayúsculas, largo
    o abreviado con cualquiera de sus directivas; el día de la semana se lee y
    no se comprueba, salvo con una semana;
  - una semana de ISO 8601 con su año, `%G-W%V-%u`, o una semana del año con
    el año, `%Y %W %a`, nombra un día, el lunes si no se lee cuál;
  - `%z` y `%:z` leen `+0100`, `+01:00` y `Z`, y `%Z` solo `UTC` y `GMT`: las
    demás abreviaturas se repiten, y `CST` es de Estados Unidos, de China y de
    Cuba;
  - el patrón lee el año, el mes y el día, o el día del año, o una semana, o
    `%s`; la hora que no lee es cero.

  Sin offset en el texto, `parseDateTime` lo lee en UTC y `parseZoned` en
  `zone`. Un texto de otra forma, o una fecha que no existe, es
  `TimeError.InvalidDateTime`. Un patrón literal con una directiva que no
  existe, o que no lee una fecha entera, es un error de compilación.

**Calendario**

~~~tondo pseudocode
pub enum Weekday { Monday, Tuesday, Wednesday, Thursday, Friday, Saturday, Sunday }
pub type IsoWeek = { year: Int, week: Int }

pub fn DateTime.add(self, delta: Duration): DateTime
pub fn DateTime.since(self, earlier: DateTime): Duration
pub fn DateTime.addDays(self, days: Int): DateTime
pub fn DateTime.addMonths(self, months: Int): DateTime
pub fn DateTime.addYears(self, years: Int): DateTime
pub fn DateTime.weekday(self): Weekday
pub fn DateTime.dayOfYear(self): Int
pub fn DateTime.isoWeek(self): IsoWeek
// y los mismos de `ZonedDateTime`, con otro `ZonedDateTime` en `since`
~~~

~~~tondo
let paid = time.parseDateTime("2026-01-31T10:00:00Z")?
console.println("{paid.addMonths(1)}")          // 2026-02-28T10:00:00Z
console.println("{paid.weekday()} {paid.isoWeek()}")   // Saturday 2026-W05
let madrid = time.zone("Europe/Madrid")?
let before = madrid.at(2026, 3, 28, hour: 12)?
console.println("{before.addDays(1)}")          // 2026-03-29T12:00:00+02:00
console.println("{before.addDays(1).since(before)}")   // 23h0m0s
~~~

- `add` da el momento `delta` después, o antes si es negativo, y `since` el
  tiempo desde `earlier`, negativo si es anterior. En un `ZonedDateTime`,
  `add` suma tiempo exacto y da la hora de su zona entonces, con su offset.
- `addDays`, `addMonths` y `addYears` mueven la fecha en el calendario y
  conservan la hora del reloj; un número negativo va hacia atrás. Un día que
  el mes no tiene queda en su último día: el 31 de enero y un mes es el 28 de
  febrero, o el 29, como en .NET, Java y jiff. `addYears` es `addMonths` de
  doce veces más. En un `ZonedDateTime`, la hora del reloj se resuelve como
  en `Zone.at`, así que un día del cambio de hora dura 23 o 25 horas. Una
  fecha fuera de 1678–2261 es un pánico.
- `weekday` es el día de la semana, `dayOfYear` el día del año desde 1, e
  `isoWeek` la semana de ISO 8601: la de su jueves, contada desde la del
  primer jueves del año, y ese año. `Display` de `Weekday` es su nombre en
  inglés, y el de `IsoWeek`, `2026-W44`. En un `ZonedDateTime` son los del
  día que marcan sus relojes.
- `DateTime`, `ZonedDateTime`, `Zone`, `Weekday` e `IsoWeek` implementan
  `Reflect`: una plantilla cargada lee sus campos y llama sus métodos,
  `{{ date.format("%d %B") }}`.

Los calendarios distintos del gregoriano quedan para una versión posterior.

#### 14.3.6 `std.env`: argumentos y entorno

`std.env` da los argumentos del programa y su entorno, que el programa puede
cambiar:

~~~tondo
import std.env

let files = env.args()
let level = match env.get("LOG_LEVEL") {
    some(value) => value,
    none => "info",
}
env.set("RUST_LOG", "debug")
env.setAll(["CC": "clang", "CFLAGS": "-O2"])
env.remove("TOKEN")
~~~

La superficie es:

~~~tondo pseudocode
pub enum EnvError { NotFound, NotADirectory, PermissionDenied, Host }

pub fn args(): Array[String]
pub fn get(name: String): String?
pub fn vars(): Map[String, String]
pub fn set(name: String, value: String)
pub fn setAll(values: Map[String, String])
pub fn remove(name: String)
pub fn currentDirectory(): String
pub fn setCurrentDirectory(path: String): Unit ! EnvError
pub fn syncNative()
pub fn hostname(): String
pub fn processId(): Int
pub fn executable(): String
pub fn invokedAs(): String
pub fn processors(physical: Bool = false): Int
pub fn workers(): Int
pub fn user(): User
pub fn system(): System
pub fn homeDirectory(): String?
pub fn configDirectory(): String?
pub fn cacheDirectory(): String?

pub type Build = {
    name: String
    version: String
    commit: String?
    modified: Bool
    target: String
    cpu: String
    compiler: String
    dependencies: Array[Dependency]
}
pub type Dependency = { name: String, version: String }
pub fn build(): Build
pub type User = { id: Int, group: Int, name: String, home: String }
pub type System = { name: String, release: String, machine: String }
~~~

- `hostname` es el nombre de la máquina, como lo da el sistema; `processId`, el
  identificador del proceso del programa; `executable`, el path absoluto de
  su ejecutable, con los enlaces simbólicos resueltos; e `invokedAs`, el nombre
  con que se le ejecutó, su `argv[0]` tal cual: `go` para un enlace llamado
  `go`, que un programa con varios nombres usa para saber cuál hace.
- `processors` es cuántos procesadores puede usar el programa a la vez, con
  su afinidad y la cuota de su cgroup: al menos 1. Con `physical: true`, los
  núcleos de la máquina, cada uno una vez aunque ejecute varios hilos. Para
  dimensionar lo que corre a la vez, `workers`.
- `workers` es cuántos workers corren a la vez el código del programa: uno por
  procesador que puede usar, o los que diga `TONDO_WORKERS` (toolchain 7.17).
  Es el número por el que dimensionar lo que se reparte entre tareas, un pool
  o los trozos de un trabajo.
- `user` es el usuario con que corre el programa: su id, el de su grupo, su
  nombre y su home, como los dicen las cuentas del sistema, con un nombre o
  un home vacíos si no los tienen. `system` es el sistema en que corre, como
  lo dice `uname`: su nombre (`Linux`, `Darwin`), su versión y la máquina
  (`x86_64`, `arm64`). Los dos se leen una vez, la primera que se piden: no
  cambian mientras el programa corre.
- `homeDirectory` es `$HOME`. `configDirectory` es donde los programas
  guardan la configuración del usuario: `$XDG_CONFIG_HOME` si es absoluto, o
  `~/.config`, en Linux, y `~/Library/Application Support` en macOS.
  `cacheDirectory` es donde guardan lo que pueden volver a hacer:
  `$XDG_CACHE_HOME` si es absoluto, o `~/.cache`, en Linux, y
  `~/Library/Caches` en macOS. Son `none` sin `$HOME`.
- `build` dice de qué se compiló el programa, leído al compilarlo: el nombre
  de su paquete, o el de su archivo sin `.to`; su `version` de `tondo.toml`,
  o `0.0.0`; el commit del repositorio git que lo contiene, si lo hay, y si
  sus archivos versionados tenían cambios sin confirmar; el target, como
  tondo lo nombra (`x86_64-linux-gnu`, `aarch64-macos`); el nivel de
  procesador, como lo nombra `--cpu` (`baseline`, `x86-64-v3`, `native`;
  7.8 del toolchain); el compilador
  (`tondo 0.1.0`); y el nombre y la versión de cada paquete del que depende,
  sin los que solo usan sus pruebas. No lleva la hora de la compilación, que
  la haría irreproducible (13).

- `args` devuelve los argumentos sin el nombre del programa, en orden. Los
  bytes que no son UTF-8 se sustituyen por `U+FFFD`, también en `get` y `vars`.
- `vars` devuelve todo el entorno ordenado por nombre.
- `set`, `setAll` y `remove` cambian el entorno de todo el programa, y los
  procesos que se lancen después lo heredan; un `Command` puede además fijar el
  entorno de un solo hijo (19.2). Un nombre vacío o con `=` o `NUL`, o un valor
  con `NUL`, produce el pánico `P0015`.
- El runtime guarda su propia copia del entorno y no llama a `setenv` del
  sistema, que no es seguro con varios threads: el código de C que llama un
  `extern fn` no ve los cambios. `syncNative()` los copia al entorno del sistema; se llama
  antes de que el código nativo lo lea y nunca mientras código nativo corre en
  otra tarea.
- `currentDirectory` y `setCurrentDirectory` leen y cambian el directorio de
  trabajo de todo el programa, contra el que se resuelven los paths relativos de
  `std.fs` y `std.process`.

### 14.4 Concurrencia de aplicación de STD-0.1B

Las tareas, los grupos, los canales y `select` pertenecen al lenguaje y al
preludio (sección 9.3 y 11.11–11.14 de la especificación del lenguaje). Esta
sección describe los módulos que los complementan para el estado compartido.

#### 14.4.4 Sincronización compartida

`std.sync` reúne el estado compartido entre tareas: primitivas de
sincronización y colecciones compartidas. Cada valor de sus tipos es un handle
hacia un estado compartido: copiarlo copia el handle, no el contenido, y todos
cumplen `Copy` salvo `Permit`. Los que guardan valores del programa cumplen
`Send` y `Share` cuando esos valores son `Send`, ya que pasan de una tarea a
otra; `sync.RwLock[T]` pide además `T: Share`, porque `read` lo presta a varias
a la vez. Los demás cumplen siempre ambas. Ninguno cumple
`Equatable` ni `Key`. Las operaciones son linealizables, salvo el recuento de
`sync.Map` y `sync.Set` descrito en 14.4.4.2. Un lock, permiso o barrera
disputado detiene la tarea, no el thread, y la espera termina al cancelar la
tarea (11.15 de la especificación del lenguaje). Ninguna de estas operaciones es
un brazo de `select`: esperar un valor, limitar capacidad o elegir entre fuentes
pertenece a los canales.

El valor protegido nunca sale como préstamo: se observa o cambia dentro de un
cierre que se ejecuta con el lock tomado, y el lock se libera siempre al volver
el cierre, también si la tarea se cancela. Volver a tomar desde la misma tarea
un lock que ya tiene produce el pánico `P0014`.

##### 14.4.4.1 Primitivas

~~~tondo pseudocode
pub fn sync.Mutex(value: T): sync.Mutex[T]
pub fn sync.Mutex.update(self, change: fn(var T): R): R
pub fn sync.Mutex.tryUpdate(self, change: fn(var T): R): R?
pub fn sync.Mutex.updateWhen(self, ready: fn(T): Bool, change: fn(var T): R): R
pub fn sync.Mutex.get(self): T
pub fn sync.Mutex.set(self, value: T)

pub fn sync.RwLock(value: T): sync.RwLock[T]
pub fn sync.RwLock.read(self, observe: fn(T): R): R
pub fn sync.RwLock.update(self, change: fn(var T): R): R
pub fn sync.RwLock.get(self): T
pub fn sync.RwLock.set(self, value: T)

pub fn sync.Semaphore(permits: Int): sync.Semaphore
pub fn sync.Semaphore.acquire(self): sync.Permit
pub fn sync.Semaphore.tryAcquire(self): sync.Permit?
pub fn sync.Permit.release(self)

pub fn sync.Once[T](): sync.Once[T]
pub fn sync.Once.getOrInit(self, init: fn(): T): T        // T ! E con init: fn(): T ! E
pub fn sync.Once.get(self): T?
pub fn sync.Once.isReady(self): Bool

pub fn sync.Barrier(parties: Int): sync.Barrier
pub fn sync.Barrier.wait(self): Bool

pub fn sync.Atomic(value: T): sync.Atomic[T]             // T: Equatable
pub fn sync.Atomic.load(self): T
pub fn sync.Atomic.store(self, value: T)
pub fn sync.Atomic.swap(self, value: T): T
pub fn sync.Atomic.compareExchange(self, expected: T, desired: T): sync.CompareExchange[T]
pub fn sync.Atomic.add(self, delta: T): T                 // T entero

pub enum sync.CompareExchange[T] {
    Exchanged(T)
    Mismatch(T)
}

pub fn sync.RateLimiter(rate: Int, per: time.Duration = time.seconds(1), burst: Int? = none): sync.RateLimiter
pub fn sync.RateLimiter.allow(self): Bool
pub fn sync.RateLimiter.wait(self)
pub fn sync.retry[T, E](work: fn(): T ! E, attempts: Int = 3, delay: time.Duration = time.milliseconds(100),
    maxDelay: time.Duration = time.seconds(10), when: (fn(ref E): Bool)? = none): T ! E
~~~

~~~tondo
import std.sync

let stats = sync.Mutex(Stats { hits: 0, misses: 0 })
stats.update((s) { s.hits += 1 })
let current = stats.get()

let requests = sync.Atomic(0)
let id = requests.add(1)
~~~

- `Mutex.update` ejecuta el cierre con acceso exclusivo al valor y devuelve su
  resultado; `tryUpdate` devuelve `none` sin esperar si otro lo tiene.
  `updateWhen` espera a que `ready` sea cierto, comprobándolo cada vez que el
  valor cambia, y entonces aplica `change` bajo el mismo lock: cubre lo que en
  otros lenguajes hace una variable de condición, sin `notify` ni wakeups
  espurios visibles. `get` devuelve una copia del valor y `set` lo reemplaza.
- `RwLock` admite varios `read` a la vez y un único `update`.
- Si un pánico interrumpe el cierre de un `update`, `tryUpdate`, `updateWhen`
  o `read`, el lock se suelta al desenrollar y el valor queda como lo dejó el
  cierre (15.9 del lenguaje). Ningún lock queda envenenado: la siguiente tarea
  lo toma con normalidad.
- Ninguna tarea espera indefinidamente un lock disputado: si una tarea lleva
  más de un milisegundo perdiéndolo frente a otras, el lock pasa a entregarse
  en orden de llegada hasta vaciar la cola, también a un escritor frente a
  lectores continuos.
- `Semaphore(n)` reparte `n` permisos. `acquire` espera uno libre. Un `Permit`
  no es `Copy`: el permiso vuelve con `release()` o al
  abandonarse el `Permit`, también al moverlo a una tarea que termina, de modo
  que `spawn fetch(url, limit.acquire())` limita la concurrencia.
- `RateLimiter` deja que el trabajo ocurra a un ritmo constante, `rate` veces
  cada `per`, y hasta `burst` de golpe tras un rato tranquilo, como un token
  bucket. `allow` dice si una más puede ocurrir ya y toma su sitio; `wait`
  espera a que pueda, y una tarea cancelada deja de esperar. Sus copias lo
  comparten: las tareas de un servidor comparten uno.
- `retry` repite el trabajo hasta que tiene éxito, `attempts` veces como
  mucho. Entre dos intentos espera una parte aleatoria de un retraso que se
  duplica desde `delay` hasta `maxDelay`, para que muchos clientes no
  reintenten a la vez; solo reintenta los errores que acepta `when`, y el
  último error es el resultado.
- `Once` inicializa su valor una sola vez. Mientras una tarea ejecuta `init`,
  las demás esperan; si `init` falla, se cancela o produce pánico, el `Once`
  sigue vacío y la siguiente llamada lo reintenta.
- `Barrier(n).wait()` espera a que lleguen `n` tareas y devuelve `true` en
  exactamente una de ellas por ronda; después la barrera se reutiliza.
- `Atomic` no expone un orden de memoria: todas sus operaciones son
  secuencialmente consistentes. Con enteros de hasta 64 bits, `Bool`, `Char` y
  `Byte` usa instrucciones atómicas; con otros tipos, los enteros de 128 bits
  incluidos, un lock. `compareExchange` nunca falla de forma espuria:
  `Exchanged(previous)` si el valor coincidía y se reemplazó, y
  `Mismatch(observed)` si no. `add` devuelve el valor nuevo y produce `P0005`
  si no cabe.
- `Semaphore` y `Barrier` exigen un número positivo; otro produce el pánico
  `P0001`.

##### 14.4.4.2 Colecciones compartidas

~~~tondo pseudocode
pub type sync.Array[T]
pub type sync.Map[K: Key, V]
pub type sync.Set[K: Key]
pub type sync.Stack[T]
pub type sync.Queue[T]

pub fn sync.Array.length(self): Int
pub fn sync.Array.isEmpty(self): Bool
pub fn sync.Array.get(self, index: Int): T?
pub fn sync.Array.set(self, index: Int, value: T): T ! CollectionError
pub fn sync.Array.compareExchange(self, index: Int, expected: T, desired: T): sync.CompareExchange[T] ! CollectionError
pub fn sync.Array.snapshot(self): Array[T]

pub fn sync.Map.length(self): Int
pub fn sync.Map.isEmpty(self): Bool
pub fn sync.Map.get(self, key: K): V?
pub fn sync.Map.contains(self, key: K): Bool
pub fn sync.Map.insert(self, key: K, value: V): V?
pub fn sync.Map.remove(self, key: K): V?
pub fn sync.Map.compareExchange(self, key: K, expected: V?, desired: V?): sync.CompareExchange[V?]
pub fn sync.Map.snapshot(self): Map[K, V]

pub fn sync.Set.length(self): Int
pub fn sync.Set.isEmpty(self): Bool
pub fn sync.Set.contains(self, key: K): Bool
pub fn sync.Set.insert(self, key: K): Bool
pub fn sync.Set.remove(self, key: K): Bool
pub fn sync.Set.snapshot(self): Set[K]

pub fn sync.Stack.length(self): Int
pub fn sync.Stack.isEmpty(self): Bool
pub fn sync.Stack.push(self, value: T)
pub fn sync.Stack.pop(self): T?
pub fn sync.Stack.get(self, index: Int): T?
pub fn sync.Stack.snapshot(self): Array[T]

pub fn sync.Queue.length(self): Int
pub fn sync.Queue.isEmpty(self): Bool
pub fn sync.Queue.push(self, value: T)
pub fn sync.Queue.popFront(self): T?
pub fn sync.Queue.get(self, index: Int): T?
pub fn sync.Queue.snapshot(self): Deque[T]
~~~

Se construyen con los literales calificados de 5.11 de la especificación del
lenguaje (`sync.Map["one": 1]`), vacías con `sync.Queue[Job]()` o
`sync.Map[String, Int]()`, sin tipos si los da a donde va
(`let jobs: sync.Queue[Job] = sync.Queue()`), o a partir de una colección de valor con
`sync.Array(values)`, `sync.Map(entries)`, `sync.Set(keys)`, `sync.Stack(values)`
o `sync.Queue(values)`. Las operaciones usan los nombres de las colecciones de
valor (10.2.3): `sync.Array` tiene longitud fija y no cambia de tamaño;
`sync.Stack` es LIFO, con la cima al final, y `sync.Queue` es FIFO con varios
productores y consumidores. `pop` y `popFront` devuelven `none` al instante si
no hay elementos. Un índice negativo cuenta desde el final. `sync.Array.set` y
`compareExchange` devuelven `CollectionError.InvalidIndex` fuera de rango. En
`sync.Map.compareExchange`, `expected = none` compara con la ausencia y
`desired = none` elimina la entrada.

`snapshot()` copia en una colección de valor el estado de un único instante: por
índice en `sync.Array`, de la base a la cima en `sync.Stack` y del frente al
fondo en `sync.Queue`. `sync.Map` y `sync.Set` no conservan un orden: su
`snapshot()` sigue un orden sin especificar. `for value in shared` recorre el
`snapshot()` tomado al empezar el bucle y no ve los cambios posteriores; solo
admite bindings por valor.

Las colecciones están hechas para la menor contención posible. `sync.Map` y
`sync.Set` leen sin locks y cada escritura bloquea solo la franja de la tabla
donde cae su clave; `sync.Queue` y `sync.Stack` no usan locks; `sync.Array`
bloquea solo la franja de posiciones de cada operación. `length()` e
`isEmpty()` tampoco toman locks: son exactos en `sync.Array`, `sync.Stack` y
`sync.Queue`, y en `sync.Map` y `sync.Set` suman un contador por franja, de
modo que son exactos cuando no hay escrituras concurrentes y, si las hay,
pueden contar unas y no otras. Las demás operaciones son linealizables.
`snapshot()` es O(n).

Un valor que `remove`, `pop`, `popFront` o `compareExchange` sacan de una
colección compartida, o que `insert` reemplaza, deja de ser suyo como deja de
serlo un local que sale de su ámbito, cuando alcanza, directamente o en lo que
contiene, algo cuyo fin ve otra parte del programa o el sistema: el extremo de
un canal, una tarea, un grupo, un proceso, un permiso, un archivo, un
descriptor u otro recurso del runtime, o un valor de función. La operación lo
suelta antes de volver, en cuanto ninguna lectura concurrente puede verlo
todavía, y el extremo de un canal del que no quedan copias se cierra. Un valor
que solo ocupa memoria, como un `String` o un registro de números, se libera
después, sin que el programa vea cuándo.

#### 14.4.5 Executors, pools y actores

`std.executor` construye políticas de ejecución sobre `spawn`, `Join` y
canales, que siguen siendo las únicas tareas: no publica otro handle de tarea,
ni un executor global, ni una segunda forma de esperar o cancelar.

~~~tondo
import std.executor

let pool = executor.pool(4, 16)?                    // ! ExecutorError
let job = pool.submit(() => fetch(url))?           // Join[T] ! SubmitError
match pool.trySubmit(() => work()) {
    ok(other) => other.wait()
    err(executor.SubmitError.Saturated) => retryLater()
    err(executor.SubmitError.Closed) => {}
}
let page = job.wait()
pool.shutdown()

let counter = executor.actor(0, 8, (total: var Int, amount: Int) { total += amount })?
let address = counter.reference()                    // ActorRef[Int]
address.send(5)?                                     // ! SendError
address.trySend(5)?
counter.stop()?                                      // ! E del handler
~~~

Un `Pool` ejecuta como mucho `workers` trabajos a la vez y mantiene como mucho
`capacity` más esperando un worker; es un handle que comparten sus copias.
`executor.pool(workers, capacity)` falla con `ExecutorError.InvalidWorkers`
si `workers < 1` y con `InvalidCapacity` si `capacity < 0`. `submit(job)`
inicia `job`, un `fn(): T`, como tarea que corre cuando hay un worker libre,
y devuelve su `Join[T]`; mientras el pool está lleno, espera. `trySubmit` no
espera y falla con `SubmitError.Saturated`. Tras `shutdown()`, ambos fallan con
`SubmitError.Closed`, también un `submit` que ya esperaba sitio. `shutdown()`
deja de admitir trabajos y espera a que terminen los admitidos. Los trabajos
arrancan según se liberan workers, sin un orden garantizado entre los que
esperan.

Cada trabajo es una tarea ordinaria cuyo `Join` posee quien la envía: el
bloque que la posee la espera al terminar, como a cualquier `Join` (11.11 del
lenguaje), y se cancela con `job.cancel()` o con un `Group`; un trabajo que
espera un worker se cancela en esa espera y no llega a empezar. Por eso el pool
no ofrece una cancelación propia ni exige cerrarse: lo que posee un trabajo es
su `Join`.

Un actor es un dueño de estado con buzón acotado. `executor.actor(state,
capacity, handle)` crea una tarea que empieza con `state` y lo cambia con
`handle: fn(var S, M): !E`, un mensaje cada vez y en el orden en que llegaron;
`capacity` negativa falla con `InvalidCapacity`. `actor.reference()` da un
`ActorRef[M]`, un handle `Copy` y `Send` que no mantiene vivo al actor.
`send(message)` espera mientras el buzón está lleno; `trySend` no espera y
falla con `SendError.Saturated`. Ambos fallan con `SendError.Stopped` cuando
el actor ya paró. Un error de `handle` para al actor.

`actor.stop()` cierra el buzón, deja que el actor procese los mensajes que ya
contiene y espera a que termine; devuelve el error de `handle` si uno lo paró.
Pararlo otra vez devuelve lo mismo. Si su dueño no lo para, el final del bloque
que posee el `Actor` lo hace del mismo modo y espera, igual que con un `Join`
que nadie consumió.

No existe un pool para trabajo bloqueante: cuando una llamada a C se queda en
el sistema, el runtime pone otro worker en su lugar, de modo que una llamada
bloqueante no detiene las tareas (16.16 del lenguaje).

#### 14.4.6 Networking

`std.net` ofrece conexiones TCP, con TLS, listeners, sockets UDP y nombres.
Cada operación espera como cualquier llamada (sección 9): la tarea se aparca
sin ocupar un worker ni un thread mientras la red trabaja, así que un servidor
puede tener una tarea por conexión. Cada operación que espera acepta su propio
`timeout`; sin él, no hay ninguno.

~~~tondo
import std.net

let stream = net.connect("example.com", 80, timeout: time.seconds(5))?
stream.write("GET / HTTP/1.0\r\nHost: example.com\r\n\r\n")?
let reply = stream.readText()?

let secure = net.connectTls("example.com", 443)?

let listener = net.listen("127.0.0.1", 0)?   // puerto 0: uno libre
console.println("{listener.address()}")
for connection in listener {
    spawn detached serve(connection)
}

let socket = net.bind("0.0.0.0", 9000)?
socket.sendTo(data, net.address("127.0.0.1", 9001)?)?
let (packet, from) = socket.receive()?

let addresses = net.resolve("example.com")?
~~~

La superficie es:

~~~tondo pseudocode
pub enum NetError {
    NotFound(String)          // el nombre no resuelve
    Refused
    TimedOut
    Reset
    Closed
    AddressInUse
    Unreachable
    InvalidAddress(String)
    Tls(String)
    Io(String)
    TooLarge(Int)             // la línea pasó `io.IoLimits.maxLineBytes`
}

pub type Address = { ip: String, port: Int, path: String }
pub fn address(text: String, port: Int): Address ! NetError
pub fn unixAddress(path: String): Address
pub fn resolve(host: String, timeout: time.Duration? = none): Array[String] ! NetError

pub type Stream
pub fn connect(host: String, port: Int, timeout: time.Duration? = none): Stream ! NetError
pub fn connectTls(host: String, port: Int, trust: String? = none, identity: Tls? = none,
    timeout: time.Duration? = none): Stream ! NetError
pub fn Stream.startTls(self, host: String, trust: String? = none, identity: Tls? = none,
    timeout: time.Duration? = none): Stream ! NetError
pub fn Stream.read(self, max: Int = 65536, timeout: time.Duration? = none): Array[Byte]? ! NetError
pub fn Stream.readLine(self, timeout: time.Duration? = none,
    limits: io.IoLimits = io.IoLimits.Default): String? ! NetError
pub fn Stream.readAll(self, timeout: time.Duration? = none): Array[Byte] ! NetError
pub fn Stream.readText(self, timeout: time.Duration? = none): String ! NetError
pub fn Stream.write(self, text: String, timeout: time.Duration? = none): Unit ! NetError
pub fn Stream.writeBytes(self, data: Array[Byte], timeout: time.Duration? = none): Unit ! NetError
pub fn Stream.closeWrite(self, timeout: time.Duration? = none): Unit ! NetError
pub fn Stream.close(self, timeout: time.Duration? = none): Unit ! NetError
pub fn Stream.reader(self): io.Reader
pub fn Stream.writer(self): io.Writer
pub fn Stream.localAddress(self): Address
pub fn Stream.remoteAddress(self): Address

pub type Tls = { certificate: String, privateKey: String, clients: String?, minimumVersion: TlsVersion }
pub enum TlsVersion { Tls12, Tls13 }
pub fn Tls.files(certificate: String, privateKey: String, clients: String? = none,
    minimumVersion: TlsVersion = TlsVersion.Tls12): Tls
pub fn Tls.pem(certificate: String, privateKey: String, clients: String? = none,
    minimumVersion: TlsVersion = TlsVersion.Tls12): Tls
pub fn Tls.from(certificates: Certificates, clients: String? = none,
    minimumVersion: TlsVersion = TlsVersion.Tls12): Tls
pub type Certificates
pub fn Certificates(protocols: Array[String] = []): Certificates
pub fn Certificates.set(self, certificate: String, privateKey: String): Unit ! NetError
pub fn Certificates.setForProtocol(self, protocol: String, name: String, certificate: String,
    privateKey: String): Unit ! NetError
pub fn Certificates.removeForProtocol(self, protocol: String, name: String)
pub fn Certificates.isServing(self): Bool

pub type Listener                             // Iterator[Stream]
pub fn listen(host: String, port: Int, tls: Tls? = none): Listener ! NetError
pub fn Listener.address(self): Address
pub fn Listener.accept(self, timeout: time.Duration? = none): Stream ! NetError
pub fn Listener.close(self)

pub type Socket
pub fn bind(host: String, port: Int): Socket ! NetError
pub fn Socket.address(self): Address
pub fn Socket.sendTo(self, data: Array[Byte], to: Address): Unit ! NetError
pub fn Socket.receive(self, timeout: time.Duration? = none): (Array[Byte], Address) ! NetError
pub fn Socket.close(self)

pub fn connectUnix(path: String, timeout: time.Duration? = none): Stream ! NetError
pub fn listenUnix(path: String): Listener ! NetError
pub fn bindUnix(path: String? = none): Socket ! NetError

pub type Ip
pub fn ip(text: String): Ip ! NetError
pub fn Ip.isV4(self): Bool
pub fn Ip.isV6(self): Bool
pub fn Ip.isLoopback(self): Bool
pub fn Ip.isPrivate(self): Bool
pub fn Ip.isUnspecified(self): Bool
pub type Network
pub fn network(text: String): Network ! NetError
pub fn Network.contains(self, member: Ip): Bool
pub fn Network.ip(self): Ip
pub fn Network.prefix(self): Int
~~~

- `connect`, `listen` y `bind` aceptan un nombre o una dirección IP;
  `connect` prueba cada dirección del nombre, en el orden del sistema, hasta
  que una responde. `resolve` da esas direcciones a quien quiera elegir.
  `address` solo acepta direcciones IP, en su forma habitual; para un nombre,
  su error indica `resolve`.
- `Stream`, `Listener` y `Socket` son handles compartidos: sus copias usan la
  misma conexión. Las lecturas y escrituras pasan por `reader()` y
  `writer()`, streams de `std.io` (10.3), así que pueden mezclarse con las
  del propio `Stream` y con `csv`, `json.decodeFrom` o cualquier consumidor
  de streams. `read` da lo que ya llegó, hasta `max` bytes, o `none` al
  final; `readAll` y `readText` leen hasta que el otro lado termina.
- Una escritura vuelve cuando la conexión tiene los bytes, que salen en orden
  mientras el programa sigue; espera solo si el otro lado no lee y ya hay
  256 KiB pendientes. Un fallo al enviarlos es el error de la escritura o el
  cierre siguientes. `closeWrite` envía lo pendiente y termina la dirección
  de escritura, y el otro lado lee el final; `close` envía lo pendiente y
  cierra la conexión. La última copia que desaparece la cierra también, y lo
  pendiente se envía por su cuenta.
- `timeout` limita esa operación; al vencer falla con `TimedOut` y la
  conexión sigue utilizable. Una tarea cancelada abandona la operación que
  espera.
- TLS confía en los certificados raíz del sistema y, si el sistema no tiene
  ninguno, en los de Mozilla; `trust` añade autoridades en las que confiar,
  como la ruta de un archivo PEM o como su texto, el que empieza con
  `-----BEGIN`. `connectTls` verifica que el certificado es para `host` antes
  de devolver la conexión. Un listener con `tls` acepta en claro y cada
  conexión hace su handshake antes de su primera lectura o escritura, cuyo
  error es si falla; así un cliente lento no retiene a los demás.
  `http.Tls` es `net.Tls`.
- Un `Tls` es lo que TLS muestra y pide: una cadena de certificados y su
  clave privada, en archivos PEM con `Tls.files` o como texto PEM con
  `Tls.pem`, como lo guardan una variable de entorno o `embed.text`; para un
  servidor, `clients` son las autoridades de cuyos clientes exige
  certificado, como hace TLS mutuo; y `minimumVersion`, la versión más baja
  que se acepta. Un error de un PEM dado como texto no lo repite. `identity`
  es el certificado que un cliente muestra al servidor que lo pide.
- Unos `Certificates` cambian mientras un servidor los muestra: `Tls.from`
  da el `Tls` de un servidor que muestra el último que `set` puso, así que
  uno renovado entra sin reiniciar, y los handshakes fallan hasta el
  primero. `protocols` son los protocolos de ALPN, como `acme-tls/1`, que
  esos servidores ofrecen, y para los que `setForProtocol` guarda el
  certificado que se muestra a un cliente que pide uno de ellos y el nombre
  de servidor dado; `isServing` dice si un servidor ya los muestra.
- `startTls` sigue la conexión sobre TLS como cliente de `host`, verificado
  como en `connectTls`, para los protocolos que empiezan en claro y piden TLS,
  como PostgreSQL, MySQL o SMTP. El `Stream` en claro queda cerrado, y lo que
  tenía sin leer o sin enviar se pierde: TLS empieza cuando el protocolo lo
  dice, sin nada en vuelo.
- Recorrer un `Listener` da cada conexión nueva hasta que se cierra,
  esperando más allá de los fallos al aceptar; `close` hace que las esperas
  de `accept` fallen con `Closed` y suelta el puerto. Un servidor atiende
  cada conexión con `spawn detached serve(connection)` (11.11 del lenguaje).
- Un datagrama llega entero o no llega, en cualquier orden y como mucho una
  vez; `sendTo` rechaza uno de más de 65 535 bytes. `Display` de una
  dirección es `127.0.0.1:80` o `[::1]:80`.
- Un socket Unix es un archivo del sistema por el que se conectan programas de
  la misma máquina, como el agente de Datadog en
  `/var/run/datadog/apm.socket`. `connectUnix`, `listenUnix` y `bindUnix` son
  `connect`, `listen` y `bind` sobre uno: streams y datagramas, con las mismas
  operaciones. Su dirección tiene `path` y no `ip` ni `port`, y `Display` la
  escribe como su path; la de una conexión TCP o UDP tiene `path` vacío.
  `unixAddress` es la dirección a la que `sendTo` envía un datagrama.
- `listenUnix` y `bindUnix` crean el archivo, y `close` lo borra. Si el path ya
  es un socket sin nadie que escuche, el que dejó un programa que terminó, lo
  reemplazan; otro archivo es `AddressInUse`. `bindUnix` sin path da un socket
  sin nombre, que solo envía.
- `ip` lee una dirección IPv4 o IPv6 en sus formas habituales, y `Display` la
  escribe en su forma canónica, la de RFC 5952 para IPv6, así que dos escrituras
  de la misma dirección son iguales y pueden ser claves. Una IPv6 que contiene
  una IPv4 (`::ffff:10.0.0.1`) es esa IPv4. `isPrivate` es verdadero para las
  redes de uso privado de RFC 1918 y RFC 4193.
- `network` lee una red en notación CIDR, `10.0.0.0/8` o `fd00::/8`, y una
  dirección sola, que es la red de esa dirección; `contains` dice si una
  dirección es suya. Una dirección o red que no se lee es `InvalidAddress`, con
  qué escribir.
- Un provider o generador no puede importar `std.net` (`E2108`).

### 14.5 El prelude y `std.math`

Todo programa tiene, sin importar nada, los métodos que el prelude da a los tipos
intrínsecos y el trait `Ordered`. El prelude está escrito en Tondo sobre
operaciones del runtime; un programa solo compila los métodos que usa. Las
posiciones de un `String` son índices de escalares, como en el lenguaje.

~~~tondo pseudocode
pub trait Ordered { fn compare(self, other: Self): Int }
~~~

`Ordered` está implementado para todos los números, `Byte`, `Char`, `String` y
`Bool`; el `compare` de los floats pone `NaN` después de cualquier otro valor y
lo iguala a sí mismo. Un programa puede implementar `Ordered` para sus tipos,
que entonces tienen `<`, `<=`, `>` y `>=` (17.8 del lenguaje).

Los números no tienen métodos del prelude: sus operaciones (`parse`,
`toString`, `abs`, `pow`, las variantes de desbordamiento, los bits, los bytes,
las conversiones nombradas, `floor`, `sqrt`...) y sus constantes son intrinsics
del lenguaje, iguales en todos los anchos (18.9 del lenguaje), y los traits
`Additive`, `Number`, `Integer` y `Fractional` también son del lenguaje (18.10).

`String`:

~~~tondo pseudocode
fn split(self, separator: String, limit: Int? = none): Array[String]   // los caracteres con ""
fn splitOnce(self, separator: String): (String, String)?
fn equalsIgnoringCase(self, other: String): Bool
fn trim(self, characters: String? = none): String
fn lines(self): Array[String]                       // sin \n ni \r\n
fn words(self): Array[String]                       // entre espacios Unicode
fn repeat(self, count: Int): String
fn padStart(self, width: Int, fill: String = " "): String
fn padEnd(self, width: Int, fill: String = " "): String
fn trimStart(self, characters: String? = none): String
fn trimEnd(self, characters: String? = none): String
fn removePrefix(self, prefix: String): String
fn removeSuffix(self, suffix: String): String
fn findLast(self, needle: String): Int?
fn count(self, needle: String): Int
fn toLower(self): String                            // reglas de Unicode
fn toUpper(self): String
fn compare(self, other: String): Int
fn chars(self): CharIterator                        // Iterator[Char], perezoso
~~~

Con `limit`, `split` da a lo sumo esas piezas, la última con el resto del
texto: `"a=b=c".split("=", limit: 2)` es `["a", "b=c"]`. `splitOnce` da el
texto antes del primer separador y el que sigue, o `none` si no lo tiene.
`equalsIgnoringCase` compara los textos tras llevar ambos a una sola forma de
mayúsculas y minúsculas de Unicode: `"Straße"` y `"STRASSE"` son iguales.
`trim`, `trimStart` y `trimEnd` quitan el espacio en blanco de Unicode, o con
`characters` los escalares de ese texto: `"--a-b--".trim("-")` es `"a-b"`.

`Char`: `isDigit`, `isLetter`, `isWhitespace`, `isUpper`, `isLower`,
`isAlphanumeric`, `isPunctuation`, `isSymbol` e `isMark` (`Bool`), estos
tres por las categorías generales de Unicode (10.1); `toUpper` y `toLower`, que cambian el escalar cuando
su otra forma es uno solo; `code(): Int`, `Char.from(code: Int): Char?` y
`compare`.

`Option[T]`: `isSome`, `isNone`, `map(fn(T): U): U?`, `andThen(fn(T): U?): U?`,
`filter(fn(T): Bool): T?`,
`okOr(error: E): T ! E` y `expect(message: String): T`, que hace pánico con el
mensaje si no hay valor. `Result[T, E]`: `isOk`, `isErr`, `map(fn(T): U): U ! E`,
`mapErr(fn(E): F): T ! F`, `andThen(fn(T): U ! E): U ! E`, `ok(): T?`,
`err(): E?` y `expect`, cuyo pánico dice el mensaje y el error: `loading the app:
LoadError.Missing`. Un pánico dentro de la librería estándar se ubica en la
llamada del programa que llegó a él; la traza conserva el frame de la librería.

`Array[T]`, que da arrays nuevos salvo los métodos `mut` y `var`:

~~~tondo pseudocode
fn first(self): T?
fn last(self): T?
fn map[U: ~Copy](self, transform: fn(T): U): Array[U]
fn filter(self, keep: fn(T): Bool): Array[T]
fn flatMap[U: ~Copy](self, transform: fn(T): Array[U]): Array[U]
fn reduce[A](self, initial: A, combine: fn(A, T): A): A
fn contains(self, value: T): Bool                   // T: Equatable, `value in array`
fn any(self, predicate: fn(T): Bool): Bool
fn all(self, predicate: fn(T): Bool): Bool
fn find(self, predicate: fn(T): Bool): T?
fn findIndex(self, predicate: fn(T): Bool): Int?
fn count(self, predicate: fn(T): Bool): Int
fn sum(self): T                                     // T: Additive; de floats, en el orden de 18.5
fn min(self): T?                                    // T: Ordered
fn max(self): T?                                    // T: Ordered
fn sorted(self): Array[T]                           // T: Ordered, estable
fn sortedBy[K: Ordered](self, key: fn(T): K): Array[T]
fn sortedWith(self, compare: fn(T, T): Int): Array[T]
fn reversed(self): Array[T]
fn replaced(self, index: Int, item: T): Array[T]   // una copia; fuera de rango, pánico
fn unique(self): Array[T]                           // T: Key
fn take(self, count: Int): Array[T]
fn drop(self, count: Int): Array[T]
fn zip[U](self, other: Array[U]): Array[(T, U)]
fn enumerate(self): Array[(Int, T)]
fn chunks(self, size: Int): Array[Array[T]]
fn windows(self, size: Int): Array[Array[T]]
fn groupBy[K: Key](self, key: fn(T): K): Map[K, Array[T]]
fn partition(self, predicate: fn(T): Bool): (Array[T], Array[T])
fn minBy[K: Ordered](self, key: fn(T): K): T?
fn maxBy[K: Ordered](self, key: fn(T): K): T?
fn uniqueBy[K: Key](self, key: fn(T): K): Array[T]
fn takeWhile(self, predicate: fn(T): Bool): Array[T]
fn dropWhile(self, predicate: fn(T): Bool): Array[T]
fn toMap[K: Key, V](self, entry: fn(T): (K, V)): Map[K, V]
fn keyedBy[K: Key](self, key: fn(T): K): Map[K, T]
fn countBy[K: Key](self, key: fn(T): K): Map[K, Int]
fn sumBy[N: Additive](self, value: fn(T): N): N
fn average(self): T?                                // T: Fractional
fn averageBy[N: Fractional](self, value: fn(T): N): N?
fn scan[A](self, initial: A, combine: fn(A, T): A): Array[A]
fn findLast(self, predicate: fn(T): Bool): T?
fn findLastIndex(self, predicate: fn(T): Bool): Int?
fn indexOf(self, value: T): Int?                    // T: Equatable
fn joinBy[U, K: Key](self, other: Array[U], key: fn(T): K, otherKey: fn(U): K): Array[(T, U)]
fn toSet(self): Set[T]                              // T: Key
fn join(self, separator: String): String            // T: Display
fn sort(mut self)                                   // T: Ordered
fn sortBy[K: Ordered](mut self, key: fn(T): K)
fn reverse(mut self)
fn swap(mut self, i: Int, j: Int)
fn retain(var self, keep: fn(T): Bool)
fn extend(var self, other: Array[T])
fn iter(self): ArrayIterator[T]                     // Iterator[T], perezoso
~~~

- `map` y `flatMap` aceptan resultados que no son `Copy` (`U: ~Copy`), como el
  `Join` de un `spawn`: `urls.map(url => spawn fetch(url))` da un
  `Array[Join[…]]`, que se espera con `wait()`, o con `waitOrCancel()` para los
  valores o el primer error, que cancela las demás (lenguaje 11.11).
- `minBy` y `maxBy` dan el primer elemento de la clave menor o mayor, `none`
  con un array vacío, y llaman a `key` una vez por elemento. `uniqueBy`
  conserva el primer elemento de cada clave, en orden, como `unique` con los
  elementos.
- `takeWhile` da los elementos antes del primero que no pasa la prueba, y
  `dropWhile` ese y todos los siguientes: `a.takeWhile(p).concat(a.dropWhile(p))`
  es `a`.
- `toMap` y `keyedBy` hacen un map en el orden en que aparece cada clave por
  primera vez; de una clave repetida gana la última, como en `Map.merge`.
  `countBy` da cuántos elementos tiene cada clave.
- `sumBy` es la suma de `value` de cada elemento, el cero de `N` con un array
  vacío; los floats se suman en el orden de 18.5 del lenguaje, como `sum`.
  `average` es la suma entre la longitud, `none` con un array vacío; con
  enteros es el error `E1105`, que dice cómo dividir su `sum()` como floats, y
  `averageBy` igual.
- `scan` da el valor acumulado tras cada elemento, tantos como elementos, sin
  `initial`: `[1, 2, 3].scan(0, (a, x) => a + x)` es `[1, 3, 6]`.
- `findLast` y `findLastIndex` buscan desde el final; `indexOf` da el primer
  índice de un elemento igual a `value`.
- `joinBy` empareja cada elemento con cada uno de `other` de la misma clave,
  en el orden del array y luego de `other`: la unión interna de dos tablas.
  Un elemento sin pareja queda fuera.
- `toSet` da el set de los elementos, en el orden en que aparecen.
- No hay `flatten`, que sería un método de una sola instancia, `Array[Array[T]]`:
  `flatMap(inner => inner)` aplana.

`Map[K, V]`: `mapValues(fn(V): W): Map[K, W]`,
`filter(fn(K, V): Bool): Map[K, V]` y `merge(other): Map[K, V]`, donde gana
`other`. `Set[T]` da sets nuevos con `union`, `intersection`, `difference`,
`symmetricDifference` (lo que está en uno y no en los dos, primero lo de
`self`), `filter(fn(T): Bool)` y `map[U: Key](fn(T): U)`, que puede dar menos
elementos; responde `isSubset`, `isSuperset` e `isDisjoint` (que ningún
elemento esté en ambos); y cambia el suyo, con `var self`, con `extend`,
`intersect`, `subtract` y `retain(fn(T): Bool)`, tras los que es lo que darían
`union`, `intersection`, `difference` y `filter`. Un set de un array es
`array.toSet()`.
`Deque[T]`: `contains(value: T): Bool`, con `T: Equatable`, como `Array`.

`Range[T]` (10.16 del lenguaje) es el valor de `start..end` y `start..=end`,
de enteros o `Char`: implementa `Iterator[T]`, tiene `contains(value: T): Bool`,
que es lo que pregunta `value in range`, `start()`, `end()`, `isInclusive()` e
`isEmpty()`, y `Display` lo escribe como se escribe (`0..10`). Un `Range[Char]`
salta los surrogates.

`Iterator[T]`, sobre cualquier iterador, incluidos los rangos, `String.chars()`,
`Array.iter()`, los cursores de `Map.keys`, `values` y `entries` y los tipos del
programa que lo implementan:

- adaptadores perezosos, que solo piden elementos a su fuente cuando se les
  piden los suyos: `map`, `filter`, `take`, `skip`, `takeWhile`, `skipWhile`,
  `enumerate`, `zip`, `chain` y `flatMap`;
- consumidores: `collect(): Array[T]`, `count`, `any`, `all`, `find`, `reduce`,
  `forEach`, y `minBy`, `maxBy`, `countBy`, `sumBy`, `averageBy`, `toMap` y
  `keyedBy`, como los del array, que leen el iterador una vez;
- los consumidores que piden más de `T` de lo que pide el trait, declarados
  fuera de él (11.5 del lenguaje): `sum` (`T: Additive`), `min` y `max`
  (`T: Ordered`), `average` (`T: Fractional`) y `toSet` (`T: Key`). Dan lo que
  da el mismo método de un array de esos elementos, los floats sumados en el
  mismo orden, y sus errores dicen qué escribir, como `sumBy` con un campo de
  cada record. Para ordenar o unir los elementos se usa `collect()` y el método
  del array.

Estos métodos trabajan sobre una copia del iterador, así que su tipo es `Copy`;
con uno afín, el error dice que se recorra con `for`.

Un cierre que se pasa a estos métodos toma los tipos de sus parámetros de la
llamada: `numbers.map(n => n * 2)`, `(0..10).filter(n => n % 2 == 0)` o
`text.chars().filter(c => c.isLetter())`.

`std.math` da las operaciones escalares con la semántica de IEEE-754 y sin
fast-math. Una operación fuera de su dominio da `NaN` o un infinito, como `/`
y `pow`; su gemelo `checked` da `MathError.Domain`:

~~~tondo pseudocode
pub enum MathError { Domain, NotANumber(String) }
pub const Pi: Float = 3.141592653589793             // el Float más cercano a π
pub const E: Float = 2.718281828459045              // y a e
pub fn sqrt(value: Float): Float                    // NaN si es negativo
pub fn ln(value: Float): Float                      // -inf en 0, NaN si es negativo
pub fn log10(value: Float): Float
pub fn log2(value: Float): Float
pub fn asin(value: Float): Float                    // NaN fuera de -1 a 1
pub fn acos(value: Float): Float
pub fn checkedSqrt(value: Float): Float ! MathError // Domain si es negativo
pub fn checkedLn(value: Float): Float ! MathError   // Domain si no es positivo
pub fn checkedLog10(value: Float): Float ! MathError
pub fn checkedLog2(value: Float): Float ! MathError
pub fn checkedAsin(value: Float): Float ! MathError // Domain fuera de -1 a 1
pub fn checkedAcos(value: Float): Float ! MathError
pub fn pow(base: Float, exponent: Float): Float
pub fn exp(value: Float): Float
pub fn sin(value: Float): Float
pub fn cos(value: Float): Float
pub fn tan(value: Float): Float
pub fn atan(value: Float): Float
pub fn atan2(y: Float, x: Float): Float
pub fn hypot(x: Float, y: Float): Float
pub fn floor(value: Float): Float
pub fn ceil(value: Float): Float
pub fn round(value: Float): Float                   // la mitad va al par
pub fn roundTiesAway(value: Float): Float           // la mitad se aleja de cero
pub fn truncate(value: Float): Float
pub fn fma(a: Float, b: Float, c: Float): Float     // redondea una vez
pub fn dot[T: Number](a: Array[T], b: Array[T]): T  // producto escalar
pub fn norm(values: Array[Float]): Float               // longitud: la raíz de dot(values, values)
pub fn gcd[T: Integer](a: T, b: T): T
pub fn lcm[T: Integer](a: T, b: T): T
~~~

`dot` es la suma de los productos de los elementos de cada posición. Dos
arrays de longitudes distintas son `P0006`. De `Float` y `Float32` suma los
productos en el orden de 18.5 del lenguaje, cada producto y cada suma
redondeados por separado; de cualquier otro `T`, multiplica y suma de
izquierda a derecha con las reglas de sus operadores, con el pánico de la
primera operación que desborda.

`BigInt` es un entero de cualquier tamaño, que nunca desborda, y `Decimal` un
decimal exacto, también de cualquier tamaño, para dinero y medidas que un
`Float` redondea. Los dos implementan `Number`, `Ordered`, `Display`,
`Encode`, `Decode` y `Reflect`, están escritos en Tondo y no dependen de la
plataforma:

~~~tondo pseudocode
pub type BigInt
pub fn BigInt.parse(text: String, radix: Int = 10): BigInt ! MathError
pub fn BigInt.toString(self, radix: Int = 10): String
pub fn BigInt.toInt(self): Int?
pub fn BigInt.abs(self): BigInt
pub fn BigInt.remainder(self, divisor: BigInt): BigInt
pub fn BigInt.pow(self, exponent: Int): BigInt
pub fn BigInt.modPow(self, exponent: BigInt, modulus: BigInt): BigInt
pub fn BigInt.gcd(self, other: BigInt): BigInt

pub type Decimal
pub enum Rounding { HalfEven, HalfUp, Down, Up, Floor, Ceiling }
pub fn Decimal.parse(text: String): Decimal ! MathError
pub fn Decimal.round(self, decimals: Int, mode: Rounding = Rounding.HalfEven): Decimal
pub fn Decimal.divide(self, by: Decimal, decimals: Int, mode: Rounding = Rounding.HalfEven): Decimal
pub fn Decimal.scale(self): Int
pub fn Decimal.toFloat(self): Float
~~~

- `+`, `-`, `*` y `/` son los de `Number`. `/` de un `BigInt` trunca hacia
  cero, como el de un `Int`, y `remainder` es el resto con el signo del
  dividendo. Dividir por cero es un pánico.
- `Decimal.parse` admite un solo signo opcional en la mantisa y otro en el
  exponente, y guiones bajos sueltos entre dígitos. El exponente está entre
  −10 000 y 10 000, ambos incluidos. El límite no se aplica al número de
  dígitos del coeficiente. Un texto inválido o fuera de rango falla con
  `MathError.NotANumber(text)`.
- `+`, `-` y `*` de un `Decimal` son exactos; un resultado cuya escala no cabe
  en un `Int` es un pánico, y `round` entre operaciones la acota. `/` da 34 cifras
  significativas, redondeadas la mitad al par, o menos si el cociente acaba
  antes (`1 / 4` es `0.25`), y `divide` los decimales que se pidan con el
  redondeo que se elija. Un `Decimal` no guarda ceros que sobran: `1.50` es
  `1.5`, `==` compara valores, y un formato fija los decimales al
  escribirlo: `"{price:.2}"`.
- Donde se espera uno de los dos, un literal es exacto (18.10 del lenguaje):
  `let n: math.BigInt = 340282366920938463463374607431768211456` y
  `let price: math.Decimal = 19.99`.
- Se escriben como números en JSON, YAML, TOML y los demás formatos, con
  todos sus dígitos, y se leen de un número o de un texto.

`Tensor` son números en varias dimensiones: una forma, el tamaño de cada eje,
cero o más, y sus valores en un bloque en orden de filas, el último índice el
que cambia más deprisa. Su rango es la longitud de la forma; el rango 0 es un
solo valor. Es un valor, que se copia como un array, y es `Send` y `Share`
cuando `T` lo es. No es un marco de aprendizaje: sin gradientes, sin otros
dispositivos, solo números.

~~~tondo pseudocode
pub type Tensor[T: Number]
pub fn Tensor[T: Number](values: Array[T], shape: Array[Int]? = none): Tensor[T]
pub fn Tensor[T: Number].fromRows(rows: Array[Array[T]]): Tensor[T]
pub fn Tensor[T: Number].zeros(shape: Array[Int]): Tensor[T]
pub fn Tensor[T: Number].filled(shape: Array[Int], value: T): Tensor[T]
pub fn Tensor[T].shape(self): Array[Int]
pub fn Tensor[T].rank(self): Int
pub fn Tensor[T].length(self): Int
pub fn Tensor[T].values(self): Array[T]
pub fn Tensor[T].at(self, indexes: ...Int): T
pub fn Tensor[T].set(mut self, value: T, indexes: ...Int)
pub fn Tensor[T].slice(self, axis: Int, index: Int): Tensor[T]
pub fn Tensor[T].reshape(self, shape: Array[Int]): Tensor[T]
pub fn Tensor[T].transposed(self, axes: Array[Int]? = none): Tensor[T]
pub fn Tensor[T].map(self, transform: fn(T): T): Tensor[T]
pub fn Tensor[T].sum(self): T
pub fn Tensor[T].sumAlong(self, axis: Int): Tensor[T]
pub fn Tensor[T: Fractional].mean(self): T
pub fn Tensor[T: Fractional].meanAlong(self, axis: Int): Tensor[T]
pub fn Tensor[T: Ordered].min(self): T?
pub fn Tensor[T: Ordered].max(self): T?
pub fn Tensor[T: Ordered].indexOfMax(self): Array[Int]?
pub fn Tensor[T].dot(self, other: Tensor[T]): T
pub fn Tensor[T].matmul(self, other: Tensor[T]): Tensor[T]
~~~

- `math.Tensor(values)` tiene rango 1 y la longitud del array; con `shape`, el
  producto de sus tamaños debe ser esa longitud. `fromRows` da rango 2 y pide
  filas de una longitud. Lo que no encaja, y un tamaño negativo, son `P0006`.
  Se llaman `math.Tensor(values)`, `math.Tensor.fromRows(rows)` y
  `math.Tensor.filled(shape, 0.0)`, donde los argumentos dan `T`, y
  `math.Tensor[Float].zeros([2, 3])` donde no (11.5 del lenguaje).
- `length` es la cuenta de todos los valores y `values` los da en orden.
  `at` y `set` toman tantos índices como el rango; otra cuenta, o un índice
  fuera de su tamaño, es `P0001`. Un índice negativo cuenta desde el final,
  como en un array. `set` cambia un valor en su sitio y conserva la forma.
- `slice` fija un índice de un eje y da un tensor de un rango menos.
  `reshape` conserva los valores y su orden; el producto de los tamaños debe
  ser el mismo, o es `P0006`. `transposed` sin `axes` invierte el orden de los
  ejes, que en rango 2 cambia filas por columnas; con `axes`, una permutación
  de `0 .. rank-1`, el eje `i` del resultado es el eje `axes[i]` del tensor, y
  otra cosa es `P0006`.
- `+`, `-`, `*` y `/` van elemento a elemento, entre tensores con
  broadcasting y con un número a cualquier lado (10.7 del lenguaje).
- `sum` es el `sum` de `values()`: de floats, en el orden de 18.5 del
  lenguaje. `sumAlong` da un tensor de un rango menos, cada valor el `sum` de
  los valores a lo largo de ese eje, en el orden de su índice. `mean` es
  `sum` dividido por `length`, y `meanAlong` cada valor de `sumAlong` dividido
  por el tamaño de su eje; son de un tensor de `Fractional` (18.10 del
  lenguaje), cuya división no redondea: `Float`, `Float32` y `math.Decimal`.
  Sin valores, la de floats es NaN. Sobre un tensor de enteros es `E1105`, que
  dice que la media es de floats y cómo dividir `sum` como floats. `min`, `max` e
  `indexOfMax` son `none` en un tensor sin valores; `indexOfMax` da los
  índices del primero de los mayores.
- `dot` toma dos tensores de rango 1 y una longitud y es `math.dot` de sus
  valores. `matmul` multiplica matrices: con rangos 2 y 2, una `n × k` por una
  `k × m` da una `n × m`; un rango 1 a la izquierda es una fila y a la
  derecha una columna, y el resultado tiene un rango menos. Cada valor del
  resultado es el `math.dot` de una fila de la izquierda y una columna de la
  derecha. Otros rangos, o tamaños que no encajan, son `P0006`.
- Se muestra como arrays anidados: `[[1.0, 2.0], [3.0, 4.0]]`. Dos tensores
  son iguales cuando sus formas y sus valores lo son. Todo formato de
  `std.serialization` lo escribe y lo lee como un registro de `shape` y
  `values`, y lo que lee debe encajar como al hacerlo.
- Un `T` que no es un `Number` es `E1105`, cuyo mensaje dice que un tensor
  guarda números.
- Los resultados de floats son los de estas definiciones en toda máquina
  (18.5 del lenguaje).

### 14.6 Arquitectura común de serialización

Cada formato ofrece dos rutas:

- **Tipada:** un tipo se codifica y decodifica directamente con los traits del
  formato, sin pasar por un árbol ni consultar reflection. El compilador
  implementa esos traits para cada record, enum y newtype cuyas partes los
  implementan; un `impl` del programa sustituye al automático.
- **Dinámica:** un árbol explícito (`json.Value`) para documentos cuyo schema no
  se conoce al compilar.

`@name("wire")` en un campo o una variante e `@ignore` en un campo (9.2 y 9.4
del lenguaje) eligen el nombre fuera del programa u omiten un campo opcional o
con valor por defecto, en todos los formatos. Un formato ofrece además lectura
y escritura por eventos, que comparten parser y emisor con las demás rutas.

### 14.7 `std.serialization`

`std.serialization` es el protocolo común de todos los formatos: los eventos en
que cada uno lee y escribe sus valores, el error que todos comparten y los traits
con los que cualquier tipo se escribe y se lee en cualquiera de ellos. Cada
formato da un `Source` y un `Sink`; ninguno define traits propios ni convierte
sus documentos a través de otro formato.

~~~tondo pseudocode
pub enum Event {
    Null
    Bool(Bool)
    Int(Int)
    Float(Float)
    Number(String)          // un número tal como lo escribe un formato de texto
    Text(String)
    Untyped(String)         // un escalar escrito como texto sin tipo, como en XML
    DateTime(String)        // fecha, hora o ambas en RFC 3339, en un formato que las tiene
    Bytes(Array[Byte])
    BeginList
    EndList
    BeginMap
    Key(String)
    EndMap
}
pub enum ErrorKind { Syntax, Type, Missing, Unknown, Range, Io, Unsupported, Invalid }
pub enum UnknownFields { Ignore, Reject }
pub type Error = { kind: ErrorKind, message: String, path: String, line: Int, column: Int,
    violations: Array[Violation] }
pub type Violation = { path: String, message: String }
pub type Note = { format: String, name: String, value: String }

pub trait Source {
    fn next(self): Event? ! Error
    fn skip(self, first: Event): Unit ! Error
    fn failure(self, kind: ErrorKind, message: String): Error
    // con implementación por defecto:
    fn rejectsUnknown(self): Bool
    fn tag(self): String?                  // el tag propio del valor leído; `none`
    fn fields(self, notes: Array[Array[Note]])
    fn value(self): Event ! Error
    fn nextKey(self): String? ! Error
    fn nextField(self, names: Array[String]): Int? ! Error
    fn unknownField(self, key: String, first: Event): Unit ! Error
    fn beginMap(self, first: Event, name: String): Unit ! Error
    fn beginList(self, first: Event, name: String): Unit ! Error
    fn endList(self): Unit ! Error
    fn required[T](self, value: T?, field: String): T ! Error
    fn missingList[T](self, field: String): Array[T] ! Error   // falta, salvo en XML: []
    fn invalid(self, violations: Array[Violation]): Error
    fn mismatch(self, first: Event, expected: String): Error
}

pub type Record = { name: String, count: Int, notes: Array[Note] }
pub type Field = { name: String, notes: Array[Note] }

pub trait Sink {
    fn null(self)
    fn bool(self, value: Bool)
    fn int(self, value: Int)
    fn float(self, value: Float)
    fn number(self, digits: String)
    fn text(self, value: String)
    fn bytes(self, value: Array[Byte])
    fn dateTime(self, text: String)    // por defecto, como texto
    fn beginList(self, count: Int)
    fn endList(self)
    fn beginMap(self, count: Int)
    fn key(self, name: String)
    fn endMap(self)
    // con implementación por defecto:
    fn omitsNone(self): Bool
    fn beginRecord(self, record: Record)   // por defecto, `beginMap`
    fn field(self, field: Field)           // por defecto, `key`
    fn tag(self, name: String)             // antes de un valor; nada
}

pub trait Encode {
    fn encode[S: Sink](self, out: S)
}
pub trait Decode {
    fn decode[S: Source](input: S, first: Event): Self ! Error
}
~~~

- `Encode` y `Decode` están implementados para todos los números, `Byte` (un
  entero de 0 a 255), `Bool`, `String`, `T?`, `Array[T]`, `Map[String, V]`,
  las tuplas de hasta ocho elementos, `time.DateTime` (texto RFC 3339 en UTC,
  o el `DateTime` del formato) y `time.Duration` (el texto de su `Display`,
  `1h30m`, que `parseDuration` lee exacto), y el compilador los implementa para cada
  record, enum y newtype del programa cuyas partes los implementan, y para cada
  unión estructural cuyos miembros los implementan, cuando el programa trae
  `std.serialization` directamente o por un formato. Una implementación escrita
  en el programa sustituye a la automática.
- Una tupla es una lista de sus elementos, en orden; al leerla, una lista de
  otra longitud falla con `Type`.
- Una unión (9.5 del lenguaje) se escribe como el miembro que tiene, sin
  etiqueta: `Map[String, Int | String | Array[String]]` es un objeto JSON con
  valores de esos tipos. Al leerla, se prueba cada miembro sobre el valor y se
  queda el primero que lo lee, en este orden, que no depende del de la unión:
  los demás miembros, por el orden de sus nombres; los floats, que leen también
  enteros; `String`; y el `Value` de un formato o de `std.reflect`, que lee
  cualquier valor. Así `Int | Float` lee `3` como `Int` y `3.5` como `Float`,
  y `Status | String` lee como `String` un texto que no es una variante. Si
  ningún miembro lo lee, falla con el error del que llegó más cerca —uno que
  leyó la forma del valor y no su contenido, como un campo que falta— o, si no
  hay ninguno, con `Type` y los miembros que esperaba.
- El `Decode` que escribe el compilador comprueba las reglas de
  `std.validate` de los campos al leer un record (14.35): si el valor rompe
  alguna, falla con `Invalid` y una `Violation` por cada regla rota, con el
  nombre de su campo y lo que pide, de `invalid`.
- Un record es un mapa con sus campos en orden de declaración; `@name("texto")`
  cambia la clave de un campo y `@ignore` lo omite, y debe tener valor por
  defecto o ser opcional. `none` es `Null`; un formato sin null (`omitsNone`)
  omite el campo, y un campo ausente toma su valor por defecto (9.2 del
  lenguaje) o, si es opcional, se decodifica como `none`. Un campo obligatorio
  ausente da `Missing`; uno desconocido se ignora salvo que el `Source` lo
  rechace.
- `@omitNone` en un campo opcional lo omite en todo formato cuando es `none`,
  en vez de escribir `Null`; en un record, omite así todos sus campos
  opcionales. En un campo que no es opcional es `E1102`. Decodificar no
  cambia: el campo ausente es `none`.
- Un record se lee miembro a miembro con `nextField(names)`, donde `names`
  son sus claves en orden de declaración: da el índice en `names` de la
  clave del miembro siguiente, leído hasta su valor, o `none` al final del
  mapa. Un miembro cuya clave no está en `names` se salta entero, o falla
  como desconocido si el `Source` los rechaza, y da `names.length()`. La
  implementación por defecto usa `nextKey`, `value` y `unknownField`; un
  formato que lee las claves en su sitio las compara ahí, sin crear una
  cadena para cada una, y salta los valores desconocidos sin crear sus
  eventos.
- Un newtype es su valor. Una variante sin payload es su nombre como texto; una
  con payload es un mapa de una sola clave, el nombre, cuyo valor es el payload,
  una lista si tiene varios componentes o un mapa si tiene campos. El nombre es
  el de su `@name("texto")` si lo lleva (9.4 del lenguaje), y al leer solo vale
  ese.
- Un entero que cabe en `Int` se escribe con `int`, y otro, como un `UInt`
  grande o uno de 128 bits, con `number` y sus dígitos: ningún entero pasa por
  un float. Un `Float32` finito se escribe con `number` y sus dígitos más
  cortos, `0.1`, y otro con `float`.
- `Decode` acepta para un número cualquiera de `Int`, `Float` y `Number`, y para
  un entero da `Range` cuando no cabe en su tipo, y para un float, cuando es
  finito y se redondearía a infinito.
- `Untyped` es el escalar de un formato que no tiene tipos, como XML: cada
  escalar lo lee de su texto. Un número, sin el espacio de alrededor; un
  `Bool`, de `true`, `false`, `1` o `0`; un texto, tal cual; una fecha, de
  RFC 3339; una variante sin payload, de su nombre. Ningún otro formato lo
  emite.
- Las anotaciones de un formato, como `@xml.Attribute`, llegan a él como
  notas: `@xml.Name("item")` es `Note { format: "xml", name: "Name", value:
  "item" }`. Para el mapa de cada record, el código del compilador llama a
  `Sink.beginRecord` con el nombre del tipo, o de la variante, sus miembros y
  sus notas; para la clave de un campo con notas, a `Sink.field`; y antes de
  leer los campos de un record, si alguno tiene notas, a `Source.fields` con
  las de cada uno, en el orden de `names`. Por defecto escriben el mapa y la
  clave, y `Source.fields` no hace nada, y cada formato lee solo las suyas,
  así que una anotación de XML no cambia el JSON del tipo.
- Un `Error` lleva dónde ocurrió como camino (`$.users[2].age`), línea y
  columna, y se muestra como `mensaje at camino (line l, column c)`, sin la
  posición cuando no la hay, como al escribir. `ErrorKind` se muestra con su
  nombre.
- Un `Sink` que no puede representar un valor lo informa al terminar el
  documento, con `Unsupported`.
- El `find(path)` del `Value` de cada formato, y el de `yaml.Document`, lee
  un camino de claves e índices: `server.port`, `items[0].name`,
  `jobs[".setup"].script`. Una clave va tras `.`, o entre `["` y `"]` si está
  vacía o tiene `.`, `[`, `]` o `"`, con `\` antes de un `"` o un `\` suyos;
  un índice, entre `[` y `]`. `""` es el valor entero, y un texto que no es
  un camino no encuentra nada.

### 14.8 `std.reflect`

`std.reflect` lee, escribe y llama por nombre sobre valores cuyo tipo una
herramienta no conoce de antemano, y describe tipos. Las reglas del lenguaje
(conversión implícita a `Value`, visibilidad, conversión por forma, errores de
compilación y coste) están en 27.10 de la especificación del lenguaje. Su
superficie es:

~~~tondo pseudocode
pub type Value
pub type Field = { name: String, value: Value }

pub fn valueOf[T: Reflect + Send](value: T): Value
pub fn opaqueOf[T: Send](value: T): Value            // tal cual: se muestra como <T>
pub fn opaqueInfo[T: ~Copy](): TypeInfo              // un TypeKind.Opaque con su nombre
pub fn get[T: Reflect, S: Reflect](value: S, path: String): T ! ReflectError
pub fn set[S: Reflect](value: mut S, path: String, new: Value): Unit ! ReflectError
pub fn call[R: Reflect, S: Reflect](target: S, method: String, args: ...Value): R ! ReflectError
pub fn callMut[R: Reflect, S: Reflect](target: mut S, method: String, args: ...Value): R ! ReflectError
pub fn convert[T: Reflect, S: Reflect + Send](value: S): T
pub fn typeOf[T: Reflect](value: T): TypeInfo
pub fn typeInfo[T: ~Copy + Reflect](): TypeInfo

pub fn Value.typeName(self): String
pub fn Value.typeInfo(self): TypeInfo
pub fn Value.to[T: Reflect](self): T ! ReflectError
pub fn Value.get(self, path: String): Value ! ReflectError
pub fn Value.set(mut self, path: String, new: Value): Unit ! ReflectError
pub fn Value.call(self, method: String, args: ...Value): Value ! ReflectError
pub fn Value.callMut(mut self, method: String, args: ...Value): Value ! ReflectError
pub fn Value.fields(self): Array[Field]
pub fn Value.elements(self): Array[Value]
pub fn Value.entries(self): Array[(Value, Value)]
pub fn Value.variant(self): String?
pub fn Value.underlying(self): Value?
pub fn Value.optional(self, name: String): Value? ! ReflectError
pub fn Value.brokenRules(self): Array[(String, String)]   // de validate.Rules: caminos y mensajes
impl Display for Value

pub trait Reflect {
    fn reflectGet(self, name: String): Value ! ReflectError
    fn reflectSet(mut self, name: String, value: Value): Unit ! ReflectError
    fn reflectFields(self): Array[Field]?
    fn reflectElements(self): Array[Value]?
    fn reflectEntries(self): Array[(Value, Value)]?
    fn reflectVariant(self): String?
    fn reflectUnderlying(self): Value?   // none unless the type is a newtype
    fn reflectCall(self, method: String, args: Array[Value]): Value ! ReflectError
    fn reflectCallMut(mut self, method: String, args: Array[Value]): Value ! ReflectError
    fn reflectShow(self, nested: Bool): String
    fn reflectFrom(value: Value): Self ! ReflectError
    fn reflectDescription(): TypeDescription
    fn reflectRules(self): Array[(String, String)]          // ninguna, si no se implementa
}

pub enum ReflectErrorKind {
    NoField
    NoMethod
    NoValue
    WrongType
    WrongArguments
    OutOfRange
}
pub type ReflectError = { kind: ReflectErrorKind, path: String, message: String }
pub fn ReflectError.noField(typeName: String, name: String, fields: Array[String]): ReflectError
pub fn ReflectError.noMethod(typeName: String, name: String, methods: Array[String]): ReflectError
pub fn ReflectError.wrongType(expected: String, value: Value): ReflectError
pub fn ReflectError.arguments(typeName: String, method: String, expected: Int, found: Int, optional: Int = 0, variadic: Bool = false): ReflectError
pub fn ReflectError.privateFields(typeName: String, value: Value): ReflectError
pub fn ReflectError.needsMut(typeName: String, method: String): ReflectError
pub fn ReflectError.opaque(typeName: String, name: String, partType: String): ReflectError
~~~

`Reflect` tiene una implementación por defecto de cada operación salvo
`reflectShow`; los constructores de `ReflectError`, `TypeDescription` y los
descriptores (`FieldInfo.of`, `VariantInfo.of`, `MethodInfo.of`,
`ParameterInfo.of`, `FunctionInfo.of`) son los que usa el código que genera el
compilador, y un `impl` escrito a mano puede usarlos.

Valores:

- `valueOf`, `get`, `call` y `typeOf` toman el valor por valor, que es una copia
  porque los valores que se reflejan son `Copy`; `set` y `callMut` lo cambian con
  un préstamo `mut`.
- Una ruta separa con `.` nombres de campo, índices de `Array` y `Deque`, índices
  de un payload de tupla, y claves de `Map[String, V]`. Un `Option` con `some`
  es transparente y uno con `none` da `NoValue`. Un newtype es un valor único:
  la ruta no entra en él.
- `get[T]` y `Value.to[T]` dan el valor si es de tipo `T`, o lo convierten por
  forma (27.10 del lenguaje); `to[Value]` es el propio valor. `set` acepta un
  valor del tipo del campo o uno que se convierte a él. Un `Map` cambia entero:
  la reflexión no inserta ni reemplaza una de sus claves.
- `call` y `callMut` buscan un método `pub` por nombre, comprueban el número de
  argumentos y convierten cada uno al tipo de su parámetro, y dan su resultado
  completo como `R`: para un método `T ! E`, `R` es `T ! E`. Se llaman los
  métodos que reciben `self` o `mut self` y parámetros por valor. Los
  parámetros con valor por defecto del final pueden faltar, uno variádico
  toma los argumentos que sobran, y uno `Value` recibe el argumento tal
  cual. `call` solo llama métodos con `self`; uno con `mut self` necesita
  `callMut`.
- `fields()` da los campos visibles de un record o del payload record de la
  variante activa; `elements()` los de un `Array`, `Deque`, `Set` o payload de
  tupla; `entries()` los pares de un `Map`; `variant()` el nombre de la variante
  activa de un enum, `Option` o `Result`; `underlying()`, lo que envuelve un
  newtype, o `none`. Una vista que no corresponde al valor está vacía. `optional(name)` da el campo, o `none` si el valor no lo tiene.
- `Display` escribe un escalar como su propio `Display` y un compuesto como
  `User { name: "Ada", age: 36 }`, `[1, 2]`, `["a": 1]` o `Set[1, 2]`, con los
  strings entre comillas dentro de un compuesto y sin los campos `priv`. Un
  record, enum o newtype con un `impl Display` en el archivo que lo declara se
  escribe con su `Display`. Lo que es `@secret` se escribe `<secret>`, salvo en
  un tipo con un `impl Display`, que decide.
- `ReflectError` dice qué ruta o método falló y su mensaje la corrección:
  "`User` has no field `nme`; its fields are `name`, `age` and `address`".
- Lo que un valor guarda para compartir, `sync.Mutex`, `RwLock`, `Atomic`,
  `Map` y `Semaphore`, y un `sql.Database`, implementan `Reflect` como
  opacos: la reflexión los lleva tal cual y no mira dentro, así que el record
  que los tiene, como la raíz que sirven `std.mcp` y `std.graphql`, también
  lo implementa. Cada error de la librería estándar, como `sql.SqlError`,
  `fs.FsError` o `json.JsonError`, se muestra como su mensaje, así que un
  método que falla con él también se llama por nombre.
- `json.Value`, `yaml.Value` y `toml.Value` implementan `Reflect` como lo
  que tienen: un texto se lee como `String`, un número como `Int` o `Float`
  y un booleano como `Bool`, y un array o un mapa da sus elementos y sus
  claves, cada uno igual; se muestran como su texto. `url.Url` se muestra
  como su texto y da sus partes por nombre. Las anotaciones de `std.xml`
  lo implementan, como las de los demás módulos.
- El compilador implementa `Reflect` para los tipos del programa, con las
  partes que no lo implementan llevadas tal cual (27 del lenguaje), cuando este
  trae `std.reflect`, directamente o por un módulo que lo pide de los tipos
  del programa, como `std.template` o `std.cli`. Un módulo que lo importa
  solo para implementarlo en sus propios tipos, como `std.json` o
  `std.uuid`, no lo trae.

Descripción de tipos:

~~~tondo pseudocode
pub type TypeId: Copy + Equatable + Key + Send + Share

pub enum TypeKind {
    Primitive(PrimitiveKind)
    Record
    Enum
    Newtype
    Tuple
    Union
    Function
    Applied(AppliedKind)
    Reference(ReferenceKind)
    Opaque
}

pub enum PrimitiveKind {
    Bool
    Int
    Int8
    Int16
    Int32
    Int128
    UInt
    UInt8
    UInt16
    UInt32
    UInt128
    Float
    Float32
    Byte
    Char
    String
    Unit
    Never
}

pub enum AppliedKind {
    Array
    Map
    Set
    Range
    Option
    Result
    Other
}

pub enum ReferenceKind {
    Ref
    Pointer
}

pub enum TypeCapability {
    Copy
    Equatable
    Key
    Send
    Share
}

pub type TypeInfo
pub type FieldInfo
pub type VariantInfo
pub type MethodInfo
pub type ParameterInfo
pub type FunctionInfo

pub type TypeDescription = {
    kind: TypeKind
    generics: Array[TypeInfo]
    fields: Array[FieldInfo]
    variants: Array[VariantInfo]
    methods: Array[MethodInfo]
    elements: Array[TypeInfo]
    underlying: TypeInfo?
}
pub fn TypeDescription.of(kind: TypeKind): TypeDescription
~~~

`TypeInfo` es un handle inmutable y barato de copiar, que calcula lo que
describe al pedirlo, así que un tipo recursivo no se expande sin fin. Un
`Ref[T]` se refleja como el valor que guarda, leído a través de él: sus
campos, elementos, entradas, variante, métodos y cómo se muestra son los del
valor; su descripción es `TypeKind.Reference(ReferenceKind.Ref)` con `T` como
argumento; cambiar una parte falla, porque su valor no cambia, y leer un
valor como `Ref[T]` crea una referencia nueva. Un `Ref` no puede contenerse a
sí mismo, así que leer a través de él termina. Su
`Display` es su nombre y los enums de descripción muestran el nombre de su
variante. Expone:

- `id(): TypeId`, `qualifiedName(): String` y `kind(): TypeKind`;
- `genericArguments(): Array[TypeInfo]` en orden de declaración;
- `capabilities(): Set[TypeCapability]` con solo capacidades que el compilador
  demuestra: `Copy`, `Equatable`, `Key`, `Send` y `Share`;
- `secret(): Bool`, si las herramientas muestran `<secret>` en lugar de un
  valor del tipo: es `@secret` o un newtype de uno;
- `underlying(): TypeInfo?`, el tipo que envuelve un newtype;
- `fields(): Array[FieldInfo]` de un record;
- `variants(): Array[VariantInfo]` de un enum;
- `methods(): Array[MethodInfo]` con los métodos `pub`; en un tipo genérico,
  los que admiten los argumentos de tipo de esa instancia: uno cuyo receptor
  pide un bound que no cumplen, o cuya firma o cuerpo necesitan de ellos otro
  bound, `Send` o `Share` (16.13 del lenguaje), no aparece, y llamarlo por
  nombre da `NoMethod`;
- `tupleElements(): Array[TypeInfo]` de una tupla o unión, en el orden canónico
  del tipo; y
- `function(): FunctionInfo?` de una función.

Los descriptores secundarios exponen consultas, sin campos públicos:

- `FieldInfo`: `name(): String`, `externalName(): String`, `typeInfo():
  TypeInfo`, `ordinal(): Int`, `docs(): String?`, `default(): Value?`, el
  valor por defecto del campo (9.2 del lenguaje), y `secret(): Bool`, si el
  campo es `@secret` o de un tipo secreto, que el código que genera el
  compilador marca con `hidden()`. `externalName()` es el
  nombre fuera del programa, el de `@name("texto")` o el suyo, que también da
  `VariantInfo.externalName()` (9.4 del lenguaje); `name()` es siempre el del
  programa. `reflectFrom` de un record da su valor por defecto a un campo
  que el valor reflejado no tiene, y construye uno cuyos campos privados lo
  tienen todos. Los ordinales conservan la posición declarada aunque se
  omitan campos privados. La documentación son las líneas `///` justo antes del
  campo, sin los marcadores y saltando las anotaciones del programa que haya
  entre ellas y él. `TypeInfo.docs()`, `VariantInfo.docs()` y
  `MethodInfo.docs()` dan igual la del tipo, la variante o el método.
- `VariantInfo`: `name(): String`, `ordinal(): Int`,
  `payloadKind(): VariantPayloadKind` (`Unit | Tuple | Record`),
  `tupleElements(): Array[TypeInfo]` y `fields(): Array[FieldInfo]`.
- `MethodInfo`: `name(): String`, `receiver(): ParameterMode` y
  `function(): FunctionInfo`, para los métodos que `call` y `callMut` pueden
  llamar.
- `ParameterInfo`: `position(): Int`, `name(): String`, `typeInfo(): TypeInfo` y
  `mode(): ParameterMode` (`Value | Ref | Mut | Var`).
- `FunctionInfo`: `parameters(): Array[ParameterInfo]`, `outcome(): TypeInfo`,
  `variadic(): Bool` y `isUnsafe(): Bool`. El resultado incluye el `Result` o
  `Option` completo.

`TypeInfo`, `FieldInfo`, `VariantInfo`, `MethodInfo` y `ParameterInfo` dan las
anotaciones del programa de lo que describen (27.13 del lenguaje):

~~~tondo pseudocode
pub fn TypeInfo.annotation[A: Reflect](self): A?
pub fn TypeInfo.annotations(self): Array[Value]
// y las mismas en FieldInfo, VariantInfo, MethodInfo y ParameterInfo
~~~

`annotation[A]()` es el valor de la anotación de tipo `A`, `none` sin ella;
`annotations()`, todas, en el orden en que están escritas.

Consultar una vista que no corresponde al kind devuelve la colección vacía o
`none`. Las colecciones están en orden canónico y no dependen de direcciones ni
de un registro global. Los descriptores no contienen offsets, tamaño, ABI,
direcciones ni bytes de un valor.

`TypeId` es una identidad opaca por artefacto: admite igualdad y hash para ser
key durante esa ejecución; no se construye desde enteros o strings, no tiene
orden ni encoding estándar.

### 14.9 `std.meta`

`std.meta` solo está disponible en el perfil `meta` (27.7 del lenguaje), para
providers de `derive` y generadores. Define las peticiones que reciben, el
builder con el que escriben fuente y sus respuestas.

~~~tondo pseudocode
pub type DeriveRequest
pub type GenerateRequest
pub type Declaration
pub enum DeclarationKind { Record, Enum, Newtype, Function }
pub type FieldView = { name: String, typeRef: TypeRef, private: Bool, annotations: Array[AnnotationView] }
pub type VariantView = {
    name: String
    fields: Array[FieldView]
    elements: Array[TypeRef]
    annotations: Array[AnnotationView]
}
pub type ParameterView = { name: String, typeRef: TypeRef, annotations: Array[AnnotationView] }
pub type AnnotationView
pub type GenericView = { name: String, bounds: Array[String] }
pub type TypeRef
pub type Input = { name: String, bytes: Array[Byte], sha256: String }
pub type SourceBuilder
pub type DeriveResponse
pub type GenerateResponse
pub enum Error {
    UnknownInput(String)
    UnknownOutput(String)
    DuplicateOutput(String)
    MissingOutput(String)
    OutputLimit
    Provider(String)
    TypeRendering(String)
}

pub fn DeriveRequest.target(self): Declaration
pub fn DeriveRequest.traitName(self): String
pub fn DeriveRequest.sourceBuilder(self): SourceBuilder
pub fn GenerateRequest.inputs(self): Array[Input]
pub fn GenerateRequest.input(self, name: String): Input ! Error
pub fn GenerateRequest.outputs(self): Array[String]
pub fn GenerateRequest.declarations(self): Array[Declaration]
pub fn GenerateRequest.sourceBuilder(self): SourceBuilder

pub fn Input.text(self): String ! Error

pub fn Declaration.name(self): String
pub fn Declaration.module(self): String
pub fn Declaration.kind(self): DeclarationKind
pub fn Declaration.typeName(self): String
pub fn Declaration.generics(self): Array[GenericView]
pub fn Declaration.fields(self): Array[FieldView]
pub fn Declaration.variants(self): Array[VariantView]
pub fn Declaration.underlying(self): TypeRef?
pub fn Declaration.parameters(self): Array[ParameterView]
pub fn Declaration.result(self): TypeRef?
pub fn Declaration.annotations(self): Array[AnnotationView]

pub fn AnnotationView.name(self): String
pub fn AnnotationView.to[T: serialization.Decode](self): T ! Error

pub fn TypeRef.identity(self): String

pub fn code(template: String, values: Map[String, String]): String
pub fn literal(value: String): String
pub fn SourceBuilder.renderType(mut self, ty: TypeRef): String ! Error
pub fn SourceBuilder.add(mut self, source: String): Unit ! Error
pub fn SourceBuilder.write(mut self, output: String, source: String): Unit ! Error
pub fn SourceBuilder.finish(self): GenerateResponse ! Error
pub fn SourceBuilder.finishDerive(self): DeriveResponse ! Error
pub fn SourceBuilder.error(mut self, message: String)
~~~

- `DeriveRequest.target()` es la vista del tipo autorizado por la declaración
  `derive`, con sus campos privados (27.4); `traitName()` es el trait como lo
  escribe el `derive`. `GenerateRequest.declarations()` da las declaraciones
  públicas de los roots del generador y las que alcanzan sus campos públicos,
  variantes y tipos envueltos; `module()` dice dónde está cada una.
- `Input.text()` lee los bytes como UTF-8, y falla con `Error.Provider` si no
  lo son.
- `literal(value)` es el texto como literal de string de Tondo, que el código
  generado lee de vuelta como el mismo texto: `"` y `\` escapados, `{` y `}`
  duplicadas, y saltos de línea, tabuladores y otros caracteres de control
  como `\n`, `\t` y `\u{...}`.
- `Declaration.typeName()` es el tipo con sus parámetros, como lo nombra la
  cabecera de un `impl`: `Page[T]`.
- Una función pública es una declaración `Function`: `parameters()` da sus
  parámetros y `result()` su resultado, con el `Result` o la `Option`
  completos; las de un tipo dan `[]` y `none`.
- Las anotaciones del programa (27.13 del lenguaje) de una declaración, un
  campo, una variante o un parámetro están en el orden en que se escriben, con
  todos sus campos, también los que toman su valor por defecto.
  `AnnotationView.name()` es su tipo como lo escribe el módulo de la
  declaración, `binding.Check`, y `to[T]()` su valor como `T`, un record del
  provider con los campos que lee, porque un provider no importa los módulos
  del programa: con `type Check = { required: Bool, min: Int? }`,
  `let check: Check = annotation.to()?`. Un `T` de otra forma falla con
  `Error.Provider`.
- Un `TypeRef` es el tipo como lo escribe el módulo de la declaración; su
  `identity()` es ese texto, y `renderType` lo escribe tal cual.
- `code` sustituye cada `$nombre` de la plantilla por su valor y `$$` por `$`;
  con una plantilla raw, la plantilla es literalmente el código generado. Un
  `$nombre` sin valor es un pánico, que el toolchain informa como fallo del
  provider.
- Un builder de `derive` admite su fuente una vez con `add`, y `finishDerive`
  exige que la tenga; el toolchain comprueba que sea exactamente el `impl`
  pedido. Uno de generador admite con `write` cada salida declarada una vez, y
  `finish` exige todas. `error` añade un diagnóstico, que impide publicar la
  respuesta.

No ofrece filesystem, environment, procesos, reloj, entropía, red ni callbacks
del compilador: todo lo que un provider o generador necesita llega en la
petición.

### 14.10 `std.json`

`std.json` implementa JSON UTF-8 según
[RFC 8259](https://www.rfc-editor.org/rfc/rfc8259.html), en modo estricto: un
único valor, sin datos detrás, sin claves duplicadas salvo que se permitan y
con la profundidad que dan sus `limits`, 128 por defecto (7.4.1). Está escrito
en Tondo sobre un tokenizador y un emisor del runtime.

~~~tondo
import std.json

type User = {
    @name("user_id")
    id: Int
    name: String
    email: String?
}

let user: User = json.decode(text)?
let back = json.encode(user, pretty: true)?

let document = json.parse(text)?
let city = document["users"][0]["address"]["city"].asText()
~~~

La superficie es:

~~~tondo pseudocode
pub enum Value {
    Null
    Bool(Bool)
    Number(Number)
    Text(String)
    Array(Array[Value])
    Object(Map[String, Value])
}
pub type Number
pub type Raw
pub alias ErrorKind = serialization.ErrorKind
pub alias JsonError = serialization.Error
pub enum UnknownFields { Ignore, Reject }

pub fn encode[T: Encode](value: T, pretty: Bool = false, canonical: Bool = false, htmlSafe: Bool = false): String ! JsonError
pub type JsonLimits = { maxNestingDepth: Int }
pub const JsonLimits.Default: JsonLimits                    // 128
pub fn decode[T: Decode](text: String, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): T ! JsonError
pub fn encodeTo[T: Encode](value: T, stream: io.Writer, pretty: Bool = false, canonical: Bool = false, htmlSafe: Bool = false): Unit ! JsonError
pub fn decodeFrom[T: Decode](stream: io.Reader, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): T ! JsonError
pub fn parse(text: String, limits: JsonLimits = JsonLimits.Default): Value ! JsonError
pub fn parseAll(text: String, limits: JsonLimits = JsonLimits.Default): Array[Value] ! JsonError
pub fn decodeAll[T: Decode](text: String, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): Array[T] ! JsonError
pub fn values[T: Decode](stream: io.Reader, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): Values[T]
pub type Values[T]                         // Iterator[T ! JsonError]
pub fn toValue[T: Encode](value: T): Value
pub fn fromValue[T: Decode](value: Value): T ! JsonError
pub fn number(text: String): Number ! JsonError
pub fn raw(text: String): Raw ! JsonError

pub fn Value.get(self, key: String): Value?
pub fn Value.at(self, index: Int): Value?
pub fn Value.find(self, path: String): Value?      // `items[0].name` (14.7)
pub fn Value.field(self, key: String): Value
pub fn Value.item(self, index: Int): Value
pub fn Value.asText(self): String?
pub fn Value.asInt(self): Int?
pub fn Value.asFloat(self): Float?
pub fn Value.asBool(self): Bool?
pub fn Value.asArray(self): Array[Value]?
pub fn Value.asObject(self): Map[String, Value]?
pub fn Value.isNull(self): Bool
pub fn Number.text(self): String
pub fn Number.toInt(self): Int?
pub fn Number.toFloat(self): Float
pub fn Raw.text(self): String

pub enum Event { Null, Bool(Bool), Number(Number), Text(String), BeginArray, EndArray, BeginObject, EndObject, Key(String) }
pub type Reader
pub type Writer
pub fn reader(text: String, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): Reader
pub fn readerFrom(stream: io.Reader, unknownFields: UnknownFields = UnknownFields.Ignore, allowDuplicateKeys: Bool = false, limits: JsonLimits = JsonLimits.Default): Reader
pub fn writer(pretty: Bool = false, canonical: Bool = false, htmlSafe: Bool = false): Writer
pub fn writerTo(stream: io.Writer, pretty: Bool = false, canonical: Bool = false, htmlSafe: Bool = false): Writer
pub fn Reader.next(self): Event? ! JsonError
pub fn Writer.null(self)
pub fn Writer.bool(self, value: Bool)
pub fn Writer.int(self, value: Int)
pub fn Writer.float(self, value: Float)
pub fn Writer.number(self, value: Number)
pub fn Writer.string(self, value: String)
pub fn Writer.key(self, name: String)
pub fn Writer.beginArray(self)
pub fn Writer.endArray(self)
pub fn Writer.beginObject(self)
pub fn Writer.endObject(self)
pub fn Writer.finish(self): String ! JsonError
pub fn Writer.flush(self): Unit ! JsonError
~~~

Codificación tipada:

- `Encode` y `Decode` son los de `std.serialization` (14.7), con la forma que
  allí se define: un record es un objeto, `none` es `null` y una variante con
  payload es un objeto de una clave. `Value`, `Number` y `Raw` los implementan
  también. Un `Reader` es un `Source` y un `Writer` es un `Sink`; los bytes se
  escriben como un string base64.
- Los campos desconocidos se ignoran, salvo con
  `unknownFields: UnknownFields.Reject`, que da `Unknown`.
- `pretty` indenta con dos espacios. `canonical` escribe
  [RFC 8785 (JCS)](https://www.rfc-editor.org/rfc/rfc8785.html), sin espacios,
  con las claves ordenadas por unidades UTF-16 y los números en la forma de
  ECMAScript para un `Float`, también en `Number` y `Raw`. Rechaza los nombres
  repetidos en un mismo objeto, los números no finitos y los que, escritos
  así, cambiarían de valor, como el entero 2^60 o un decimal con más cifras
  de las que guarda un `Float`. Fuera de ese modo, un float no finito se
  escribe `null`. Para conservar un número así, escríbase como texto.
- `htmlSafe` escribe `<`, `>`, `&`, U+2028 y U+2029 en los strings como
  `\u003c`, `\u003e`, `\u0026`, `\u2028` y `\u2029`, para poner el JSON
  dentro de un `<script>` de HTML sin que lo cierre. `canonical` lo ignora,
  porque JCS fija la forma de cada string.

Documentos dinámicos:

- `parse` da un `Value`. `document["key"]` y `document[index]` leen un miembro o
  un elemento, o `Null` cuando no existe, de modo que un camino se encadena sin
  comprobar cada paso; `get` y `at` dan `none` en su lugar. `asText`, `asInt`,
  `asFloat`, `asBool`, `asArray` y `asObject` dan el contenido cuando es de ese
  tipo. Un objeto conserva el orden de sus claves.
- Un `Number` guarda el número tal como se escribió, sin perder precisión antes
  de que el programa elija `toInt` o `toFloat`.
- Un `Raw` guarda un valor JSON validado sin interpretarlo, por ejemplo un
  payload que otra parte del programa decodificará, y se escribe tal cual.

Lectura y escritura por eventos:

- Un `Reader` entrega `Event`s en orden y `none` tras el documento; un `Writer`
  recibe valores, claves y corchetes y `finish()` da el texto. Como `Source` y
  `Sink` son la base de `encode` y `decode`.
- `finish` y `flush` dan el primer error de codificación o escritura como
  `JsonError`. Un fallo del stream tiene clase `Io`. Con `canonical` se valida
  el documento antes de entregarlo al stream.
- Un `Writer` solo escribe JSON bien formado. Un valor sin su clave en un
  objeto, una clave fuera de un objeto, dos claves seguidas, un cierre que no
  corresponde o un segundo valor en la raíz dan un `JsonError` de clase
  `Syntax` en `finish` o `flush`; lo que un stream ya recibió no se retira.
  `finish` rechaza también un documento vacío o a medias. `flush` entrega lo
  escrito aunque el documento esté a medias, salvo con `canonical`, y tras un
  documento completo puede empezar otro, con un espacio delante si el anterior
  es un número, `true`, `false` o `null`. Fuera de `canonical` no se buscan
  nombres repetidos.
- `encode` y `encodeTo` dan ese mismo error cuando un `Encode` escribe sus
  eventos en un orden que no es JSON.
- `readerFrom` lee un stream de `std.io` a medida que el documento lo necesita, y
  `writerTo` le entrega la salida a medida que crece; `flush` entrega lo
  pendiente y devuelve los fallos de escritura. Solo la parte en curso del
  documento está en memoria, salvo con `canonical`, que ordena las claves al
  final. `decodeFrom` y `encodeTo` son `decode` y `encode` sobre ellos.
- `parseAll` y `decodeAll` leen un texto con varios valores seguidos, con
  espacio entre ellos o sin él, como los escribe `go list -json`; un texto
  vacío no tiene ninguno. `values` lee así un stream, y da cada valor cuando
  se le pide y llega; tras un error no da más.

Un `JsonError` da su clase, un mensaje, el camino del valor (`$.users[2].age`)
y la línea y columna; su `Display` es
`expected an integer, found a string at $.users[2].age (line 3, column 10)`. No
copia el documento ni el valor de un campo.

### 14.11 `std.messagepack`

`std.messagepack` lee y escribe la
[especificación MessagePack](https://github.com/msgpack/msgpack/blob/master/spec.md)
binaria sobre un decodificador y un codificador del runtime.

~~~tondo
import std.messagepack

let bytes = messagepack.encode(packet)
let back: Packet = messagepack.decode(bytes)?
let document = messagepack.parse(bytes)?
~~~

La superficie es:

~~~tondo pseudocode
pub enum Value {
    Nil
    Bool(Bool)
    Int(Int)
    UInt(UInt)              // un entero mayor que `Int.Max`
    Float(Float)
    Text(String)
    Bytes(Array[Byte])
    Timestamp(String)       // RFC 3339 en UTC
    Array(Array[Value])
    Map(Map[String, Value])
}
pub alias MessagePackError = serialization.Error
pub alias UnknownFields = serialization.UnknownFields

pub type MessagePackLimits = { maxNestingDepth: Int }
pub const MessagePackLimits.Default: MessagePackLimits      // 128
pub fn decode[T: serialization.Decode](input: Array[Byte], unknownFields: UnknownFields = UnknownFields.Ignore,
    limits: MessagePackLimits = MessagePackLimits.Default): T ! MessagePackError
pub fn encode[T: serialization.Encode](value: T): Array[Byte]
pub fn parse(input: Array[Byte], limits: MessagePackLimits = MessagePackLimits.Default): Value ! MessagePackError

pub type Writer                                   // un serialization.Sink
pub fn writer(): Writer
pub fn writerTo(stream: io.Writer): Writer
pub fn Writer.nil(self)
pub fn Writer.bool(self, value: Bool)
pub fn Writer.int(self, value: Int)
pub fn Writer.float(self, value: Float)
pub fn Writer.string(self, value: String)
pub fn Writer.bytes(self, value: Array[Byte])
pub fn Writer.beginArray(self, count: Int)
pub fn Writer.beginMap(self, count: Int)
pub fn Writer.value[T: serialization.Encode](self, value: T)
pub fn Writer.finish(self): Array[Byte]
pub fn Writer.flush(self): Unit ! MessagePackError

pub fn Value.isNil(self): Bool
pub fn Value.get(self, key: String): Value?
pub fn Value.at(self, index: Int): Value?
pub fn Value.find(self, path: String): Value?      // `items[0].name` (14.7)
pub fn Value.asText(self): String?
pub fn Value.asInt(self): Int?
pub fn Value.asFloat(self): Float?
pub fn Value.asBool(self): Bool?
pub fn Value.asBytes(self): Array[Byte]?
pub fn Value.asTimestamp(self): String?
pub fn Value.asArray(self): Array[Value]?
pub fn Value.asMap(self): Map[String, Value]?
impl Display for Value                     // como JSON
~~~

- El codificador usa la forma más corta de cada entero y longitud; el
  decodificador acepta todas las formas. Un `str` es texto y debe ser UTF-8; un
  `bin` son bytes (`serialization.Bytes` en un tipo); la extensión timestamp
  (-1) es un `DateTime`, que `time.DateTime` lee y escribe. Otra extensión es un
  error.
- Las claves de un mapa son texto, o enteros leídos como sus dígitos. Un entero
  sin signo que no cabe en `Int` es un `Number`: un `UInt` en un campo `UInt`,
  un error para un campo `Int`, un `Float` en `Value`. Un entero escrito con
  `number` es el entero del formato si cabe en 64 bits, con o sin signo; uno
  mayor no tiene forma en MessagePack, y `encode` hace pánico con lo
  ocurrido.
- Un `Encode` escrito a mano que declara otro número de elementos de los que
  escribe es un error de programa: `encode` hace pánico con lo ocurrido.
- Los errores de lectura llevan el camino y el byte donde ocurrieron.
- Un `Writer` escribe por partes: valores sueltos, la cabecera de un array o
  de un mapa con su número de elementos, que siguen, y con `value` cualquier
  valor con `Encode`. `finish` da los bytes escritos, y `writerTo` los entrega
  a un stream de `std.io` a medida que crecen, con `flush` al final. No
  comprueba que lleguen tantos elementos como dice una cabecera, así que un
  array puede escribirse por trozos: un envío que acumula sus elementos con
  `value` y solo al final sabe cuántos son escribe su cabecera en otro
  `Writer` y la pone delante.

### 14.12 `std.protobuf`

`std.protobuf` lee y escribe [Protocol Buffers](https://protobuf.dev/programming-guides/encoding/),
el formato binario de gRPC, en proto2 y proto3. Un record cuyos campos llevan
número es un mensaje, y también uno con `@protobuf.Name` sin ellos, vacío o
con solo un `oneof`; un enum cuyas variantes llevan número es un enum de
protobuf; el compilador escribe su implementación de `Message` y de `Enum`
desde esas anotaciones, campo a campo y con el tipo exacto de cada uno.

~~~tondo
import std.protobuf

@protobuf.Name("users.v1.User")
pub type User = {
    @protobuf.Field(1) name: String = ""
    @protobuf.Field(2) id: Int = 0
    @protobuf.Field(3, encoding: protobuf.Encoding.ZigZag) delta: Int32 = 0
    @protobuf.Field(4) emails: Array[String] = []
    @protobuf.Field(5) manager: User? = none
}

let bytes = protobuf.encode(user)
let back = protobuf.decode[User](bytes)?
~~~

La superficie es:

~~~tondo pseudocode
pub annotation Field = { number: Int, encoding: Encoding = Encoding.Default, packed: Bool = true,
    name: String = "" }
pub enum Encoding { Default, ZigZag, Fixed, Group, Wrapper, Struct, List }
pub annotation Value = { number: Int }
pub annotation Name = { name: String }
pub annotation Unknown = {}
pub type UnknownFields
pub fn UnknownFields.isEmpty(self): Bool

pub trait Message {
    fn writeTo(self, out: Writer)
    fn readFrom(input: Reader): Self ! ProtobufError
    fn protobufName(): String
    fn writeJson(self, out: JsonWriter): !ProtobufError
    fn readJson(input: JsonReader, value: json.Value): Self ! ProtobufError
}
pub trait Enum {
    fn number(self): Int32
    fn fromNumber(number: Int32): Self?
    fn protobufValueName(self): String
    fn fromProtobufValueName(name: String): Self?
}
pub alias ProtobufError = serialization.Error

pub fn encode[T: Message](value: T, deterministic: Bool = false): Array[Byte]
pub type ProtobufLimits = { maxNestingDepth: Int }
pub const ProtobufLimits.Default: ProtobufLimits            // 128
pub fn decode[T: Message](bytes: Array[Byte], limits: ProtobufLimits = ProtobufLimits.Default): T ! ProtobufError
pub fn encodeTo[T: Message](value: T, out: io.Writer, deterministic: Bool = false): Unit ! io.IoError
pub fn decodeFrom[T: Message](input: io.Reader, limits: ProtobufLimits = ProtobufLimits.Default): T ! ProtobufError
pub fn toJson[T: Message](message: T, protoNames: Bool = false): String ! ProtobufError
pub fn fromJson[T: Message](text: String, ignoreUnknown: Bool = false): T ! ProtobufError

pub type Empty = {}
pub type Any = { typeUrl: String = "", value: Array[Byte] = [] }
pub fn pack[T: Message](message: T): Any
pub fn Any.unpack[T: Message](self): T ! ProtobufError
pub type FileDescriptor = { name: String, symbols: Array[String] = [], bytes: Array[Byte] = [],
    imports: Array[FileDescriptor] = [] }

pub type Writer       // lo que llama el código del compilador: int32, string, message...
pub type Reader
pub type JsonWriter   // y su JSON: field, int64, enumValue, timestamp...
pub type JsonReader
~~~

- **Tipos.** Un campo es un `Int32` (int32), `Int` (int64), `UInt32` (uint32),
  `UInt` (uint64), `Float32` (float), `Float` (double), `Bool`, `String` o
  `Array[Byte]` (bytes); un mensaje; un enum de protobuf; `time.DateTime`
  (`google.protobuf.Timestamp`); `time.Duration` (`google.protobuf.Duration`);
  o `json.Value` (`google.protobuf.Value`); o un alias de uno de ellos, como
  `protobuf.JsonValue`. `encoding: ZigZag` escribe un
  entero con signo como sint32 o sint64, y `Fixed` un entero en 4 u 8 bytes,
  por su ancho: fixed32, fixed64, sfixed32 o sfixed64. `Group` escribe un
  mensaje como grupo de proto2; `Wrapper`, un `T?` escalar como el envoltorio
  de `google.protobuf` (`Int32Value`, `StringValue`...); `Struct` y `List`, un
  `json.Value` como `Struct` o `ListValue`.
- **Presencia.** Un campo con valor por defecto no se escribe mientras lo
  tiene, como proto3 hace con sus ceros, y al leerlo toma ese valor si falta.
  Uno opcional, `T?`, se escribe si tiene valor. Uno sin defecto ni `?` es
  obligatorio, como el `required` de proto2: se escribe siempre, y si falta
  al leer es `Missing`.
- **Repetidos y mapas.** Un `Array[T]` es un campo `repeated`; uno de números
  o de un enum se escribe empaquetado salvo con `packed: false`, y al leer se
  aceptan las dos formas. Un `Map[K, V]` es un `map`, con clave entera, `Bool`
  o `String`; `deterministic` escribe sus entradas ordenadas por clave, para
  que mensajes iguales den bytes iguales.
- **Enums.** Cada variante lleva su número, `@protobuf.Value(n)`. Un enum con
  una variante `Unrecognized(Int32)` es abierto, como los de proto3, y guarda
  ahí un número que no conoce. Uno sin ella es cerrado, como los de proto2, y
  un número desconocido deja el campo como estaba.
- **`oneof`.** Es un enum cuyas variantes llevan número, `@protobuf.Field(n)`,
  y un valor cada una; el campo del mensaje es `T?` y no lleva número.
- **Desconocidos.** Un campo `@protobuf.Unknown` de tipo `UnknownFields`
  guarda los campos que el mensaje no conoce, que se escriben de nuevo tras
  los suyos; sin él, se descartan. Con `@ignore`, los demás formatos lo
  omiten.
- **Nombre.** `@protobuf.Name("users.v1.User")` da el nombre completo del
  mensaje, que usan `Any` y gRPC; sin ella, es el nombre del tipo. `pack`
  guarda un mensaje en un `Any` con la URL `type.googleapis.com/` y ese
  nombre, y `unpack` falla con `Type` si el `Any` guarda otro.
- **Errores.** Un campo sin número, un número repetido o fuera de 1 a
  536870911 (o en 19000 a 19999, que protobuf reserva), un tipo o una
  codificación que protobuf no tiene, o una variante de un enum sin número
  son `E1910`, que dice qué escribir. Leer falla con `Syntax` ante un varint,
  una longitud, un tipo de cable o un UTF-8 que no valen, o mensajes y grupos
  anidados más de `limits.maxNestingDepth` niveles, 128 por defecto; el error
  lleva la ruta del campo y, como `column`, el byte donde empieza.
- Un tipo de mensaje se escribe también en los demás formatos con su
  `Encode` y su `Decode`, como cualquier record.

**Archivos `.proto`.** Un archivo `.proto` entre las fuentes de un paquete es
un módulo, sin nada en el manifiesto: `src/api/user.proto` del paquete `app`
se importa con `import app.api.user` (lenguaje 6.1). El compilador lee los
`.proto` del paquete juntos y escribe para cada uno los records y enums
anotados de arriba:

- **Mensajes.** Un mensaje es un record con `@protobuf.Name` y su nombre
  completo; uno anidado, `Outer.Inner`, es `OuterInner`, y uno que se llama
  como un tipo del prelude lleva `Message` detrás. Un campo `user_id` es
  `userId`, una palabra reservada lleva `_` detrás, y un `json_name` propio es
  su `@name`. Cada mensaje guarda sus campos desconocidos en `unknownFields`.
- **Campos de proto3.** Un escalar es `T` con su cero por defecto, `optional`
  y un mensaje son `T?`, `repeated` es `Array[T]`, `map` es `Map[K, V]` y un
  `oneof` es `T?` de un enum cuyo nombre es el del mensaje y el del `oneof`.
- **Campos de proto2.** `required` es `T`, sin valor por defecto. `optional`
  es `T?`, o `T = v` sin presencia con `[default = v]`, que no se escribe
  mientras lo tiene. Los `repeated` de números van sin empaquetar salvo con
  `[packed = true]`, y un `group` es un mensaje de su nombre escrito como
  grupo, en un campo de su nombre en minúsculas.
- **Enums.** Cada valor es una variante: `STATUS_ACTIVE` del enum `Status` es
  `Active`, sin el nombre del enum delante, con `@name("STATUS_ACTIVE")` para
  los demás formatos. Los de proto3 son abiertos y los de proto2 cerrados.
  `Display` escribe el nombre del valor en el `.proto`.
- **Tipos de Google.** `Timestamp`, `Duration`, `Struct`, `Value`,
  `ListValue`, `Empty`, `Any`, `FieldMask` y los envoltorios son los tipos de
  arriba; un `import` de `google/protobuf/` no necesita archivo.
- **Imports y nombres.** Un `import` nombra otro `.proto` del paquete por su
  ruta desde la raíz de las fuentes, y un tipo se busca como lo busca
  `protoc`, del scope más interno hacia fuera; uno de otro archivo es un
  tipo de su módulo.
- **Fuera.** Las editions son un error que dice qué escribir. Los `extend`,
  `option`, `reserved` y `extensions` no generan nada, y los campos de una
  extensión viajan como desconocidos.
- **JSON.** `toJson` y `fromJson` siguen el mapeo de proto3 a JSON, como
  `protojson` de Go:
  - los campos van por su nombre en lowerCamel (el de `json_name`, o su
    `@name`), o con `protoNames` por el del `.proto` (el `name` de
    `@protobuf.Field`);
  - los valores por defecto no se escriben;
  - los enteros de 64 bits van como texto, los bytes en Base64 y los valores
    de un enum por su nombre;
  - un `float` o un `double` que no es un número va como `"NaN"`,
    `"Infinity"` o `"-Infinity"`;
  - los tipos de Google van en su forma: `Timestamp` en RFC 3339 en UTC,
    `Duration` como `"1.5s"`, `FieldMask` como texto, los envoltorios como
    su valor y `Struct`, `Value` y `ListValue` como el JSON que guardan;
  - un `Any` va con `@type` y los campos de su mensaje, o con `value` para
    un tipo de Google, y su tipo se busca entre los mensajes del programa,
    que el compilador lista; uno que no es del programa falla.

  `fromJson` lee los dos nombres de un campo, los números como número o
  como texto, los valores de un enum por nombre o por número, Base64 de
  los dos alfabetos y `null` como el valor por defecto; un campo que el
  mensaje no tiene falla, salvo con `ignoreUnknown`. El compilador escribe
  `writeJson` y `readJson` de cada mensaje, y los nombres de cada enum.
- **Servicios.** Un `service` da un trait con sus llamadas, la función que
  hace de un valor que lo implementa el servicio que un servidor sirve, y un
  cliente, de `std.grpc` (14.41).
- **Descriptores.** El módulo de cada `.proto` da `fileDescriptor()`, un
  `FileDescriptor`: su ruta, los nombres completos que declara (mensajes,
  enums, servicios y sus llamadas, y extensiones), su `FileDescriptorProto`
  como lo escribe protoc, con las opciones de `descriptor.proto`, los
  `reserved`, los rangos de `extensions` y los campos de cada `extend`, y
  los de los archivos que importa; las opciones propias, `(nombre)`, no se
  escriben, y los de `google.protobuf` describen sus mensajes. Con ellos la reflexión de `std.grpc` describe un
  servidor.
- Lo que un `.proto` dice mal, importa sin tenerlo o nombra sin declararlo es
  `E1911`, en su línea.

### 14.13 `std.yaml`

`std.yaml` lee y escribe un subset seguro y portable de
[YAML 1.2](https://yaml.org/spec/1.2.2/) sobre un parser y un emisor del
runtime. No reproduce los dialectos históricos de YAML ni convierte el parser en
una superficie de ejecución.

~~~tondo
import std.yaml

type Server = { host: String, port: Int, tls: Bool? }

let servers: Array[Server] = yaml.decode(text)?
let back = yaml.encode(servers)
let every = yaml.decodeAll[Server](stream)?
~~~

La superficie es:

~~~tondo pseudocode
pub enum Value {
    Null
    Bool(Bool)
    Int(Int)
    Float(Float)
    Text(String)
    Array(Array[Value])
    Map(Map[String, Value])
    Tagged(String, Value)
}
pub alias YamlError = serialization.Error
pub alias UnknownFields = serialization.UnknownFields

pub type YamlLimits = { maxNestingDepth: Int }
pub const YamlLimits.Default: YamlLimits                    // 128
pub fn decode[T: serialization.Decode](text: String, unknownFields: UnknownFields = UnknownFields.Ignore,
    limits: YamlLimits = YamlLimits.Default): T ! YamlError
pub fn decodeAll[T: serialization.Decode](text: String, unknownFields: UnknownFields = UnknownFields.Ignore,
    limits: YamlLimits = YamlLimits.Default): Array[T] ! YamlError
pub fn encode[T: serialization.Encode](value: T): String
pub fn encodeAll[T: serialization.Encode](values: Array[T]): String
pub fn parse(text: String, limits: YamlLimits = YamlLimits.Default): Value ! YamlError
pub fn parseAll(text: String, limits: YamlLimits = YamlLimits.Default): Array[Value] ! YamlError
pub fn load(text: String, limits: YamlLimits = YamlLimits.Default): Document ! YamlError

pub fn Value.isNull(self): Bool
pub fn Value.get(self, key: String): Value?
pub fn Value.at(self, index: Int): Value?
pub fn Value.find(self, path: String): Value?      // `jobs[".setup"].script` (14.7)
pub fn Value.asText(self): String?
pub fn Value.asInt(self): Int?
pub fn Value.asFloat(self): Float?                 // también de un entero
pub fn Value.asBool(self): Bool?
pub fn Value.asArray(self): Array[Value]?
pub fn Value.asMap(self): Map[String, Value]?
impl Display for Value                             // como documento YAML

pub type Document                                  // un documento que conserva su texto
pub type Node = { value: Value, line: Int, column: Int, comment: String?, kind: NodeKind,
    style: NodeStyle, tag: String?, anchor: String? }
pub enum NodeKind { Scalar, Sequence, Map }
pub enum NodeStyle { Plain, SingleQuoted, DoubleQuoted, Literal, Folded, Block, Flow, Alias }
pub fn Document.value(self): Value
pub fn Document.find(self, path: String): Node?    // `jobs.build.steps[0]` (14.7); la raíz es `""`
pub fn Document.set[T: serialization.Encode](mut self, path: String, value: T): !YamlError
pub fn Document.insert[T: serialization.Encode](mut self, path: String, index: Int, value: T): !YamlError
pub fn Document.remove(mut self, path: String): !YamlError
pub fn Document.text(self): String
pub fn Document.writeTo(self, out: io.Writer): !io.IoError
~~~

- El schema implícito es Core: `null`, `~` y un escalar vacío son null; `true` y
  `false` (también `True`, `TRUE`...) son los únicos booleanos; enteros
  decimales, `0o` y `0x`, y floats finitos. Cualquier otro escalar, y todo escalar
  entre comillas, es texto: `yes`, `on` y las fechas también. Un entero que no
  cabe en `Int` es un `Number`.
- Los tags core (`!!str`, `!!int`, `!!float`, `!!bool`, `!!null`, `!!seq`,
  `!!map`) dan el tipo del valor; otro tag core es un error, y `!` solo dice
  que un escalar es texto. Un valor con un tag propio, como el
  `!reference [.setup, script]` de GitLab, es `Tagged(tag, valor)`: el tag como
  se escribe, `!reference`, o `!<uri>` para un URI entero, y el valor, cuyos
  escalares son texto. `get`, `find`, `asText` y los demás métodos leen el
  valor bajo el tag; `encode` lo escribe con él, y un tipo que se decodifica
  lee el valor. Lo da el `tag()` del `Source` de YAML, y el `tag(name)` del
  `Sink` lo escribe; los demás formatos no tienen tags. Las claves son texto y
  no se repiten en un mapa. `.inf` y `.nan` son un error, y un float no finito se
  escribe `null`.
- Una clave `<<` es de merge: su valor, un mapa o una lista de mapas
  (normalmente alias), aporta las claves que el mapa no tiene, y en una lista
  gana el primero que la tiene. `parse` y `decode` ven el mapa ya mezclado;
  otro valor bajo `<<` es un error.
- Un alias repite el valor de su ancla, que debe estar completa antes; un
  documento no puede superar el millón de valores con sus alias expandidos.
- `decode` exige exactamente un documento; `decodeAll` y `parseAll` leen todos
  los que separa `---`, y `encodeAll` los escribe así. Un texto que necesita
  comillas se escribe entre ellas, y uno de varias líneas como bloque `|`,
  salvo que el bloque lo cambie: con un retorno de carro, con más de un salto
  al final o hecho solo de saltos, todos los textos de la salida van entre
  comillas.
- Los errores llevan el camino, la línea y la columna del valor.
- Un `Document` es para editar un archivo de configuración sin perder lo que
  escribió una persona. `load` lee el primer documento del texto y guarda el
  texto y dónde está cada nodo. `find` da el valor de un camino de claves e
  índices, su línea y columna, desde 1, y su comentario sin `#`: el de su
  línea, o el de la línea de su clave si es un mapa o una lista en bloque, o
  si no las líneas de comentario justo encima de su clave. Una clave que
  aporta `<<` está en `value()` pero no es un nodo del texto.
- `set` escribe el valor como lo escribe `encode`: en lugar del anterior,
  como clave nueva al final de su mapa, o como el elemento siguiente al
  final de su lista, con las claves que falten del camino; un índice más allá
  del siguiente es un error. El resto del texto queda igual, byte a byte: sus
  comentarios, su orden y sus estilos. El comentario de la línea de la clave
  se queda en ella; los de dentro de un mapa o una lista que se reemplaza se
  van con ellos. Un mapa o una lista en estilo flow, `{...}` o `[...]`, que
  gana una clave o un elemento se escribe de nuevo en bloque. El tag propio
  del valor anterior se va con él.
- Un `Node` dice también qué es (`kind`; un alias, lo que es el valor de su
  ancla), cómo está escrito (`style`: un escalar plano, entre `'`, entre `"`,
  literal `|` o plegado `>`; una secuencia o un mapa en bloque o en flow; o un
  alias `*nombre`), y su tag y el nombre de su ancla como los tiene el texto.
- `insert` pone un valor en la secuencia de un camino antes de su elemento
  `index`, o al final si `index` es su longitud, como un elemento nuevo con
  el sangrado de los demás y antes de las líneas de comentario que tenga
  encima el elemento que desplaza. `remove` quita un valor de su mapa o su
  secuencia con sus líneas y las de comentario justo encima; la raíz no se
  quita. Una secuencia o un mapa en flow se escriben de nuevo, y uno que
  queda vacío se escribe `{}` o `[]`. El resto del texto queda igual.
- `text` da el texto con sus cambios y `writeTo` lo escribe en un stream sin
  copiarlo. El documento entero está en memoria, como texto y como el índice
  de sus nodos.

### 14.14 `std.toml`

`std.toml` lee y escribe documentos [TOML 1.1](https://toml.io/en/v1.1.0) UTF-8
para datos de aplicación, sobre un parser y un escritor del runtime. No es el
parser de `tondo.toml` del toolchain. Los comentarios se descartan y no hay
includes, interpolación de entorno ni ejecución.

~~~tondo
import std.toml

type Server = { host: String, port: Int, tls: Bool? }
type Config = { name: String, started: time.DateTime, servers: Array[Server] }

let config: Config = toml.decode(text)?
let back = toml.encode(config)?
let port = toml.parse(text)?.find("servers")
~~~

La superficie es:

~~~tondo pseudocode
pub enum Value {
    Text(String)
    Int(Int)
    Float(Float)
    Bool(Bool)
    DateTime(String)        // tal como se escribió: `1979-05-27T07:32:00Z`
    Array(Array[Value])
    Table(Map[String, Value])
}
pub alias TomlError = serialization.Error
pub alias UnknownFields = serialization.UnknownFields

pub type TomlLimits = { maxNestingDepth: Int }
pub const TomlLimits.Default: TomlLimits                    // 64
pub fn decode[T: serialization.Decode](text: String, unknownFields: UnknownFields = UnknownFields.Ignore,
    limits: TomlLimits = TomlLimits.Default): T ! TomlError
pub fn encode[T: serialization.Encode](value: T): String ! TomlError
pub fn parse(text: String, limits: TomlLimits = TomlLimits.Default): Value ! TomlError

pub fn Value.get(self, key: String): Value?
pub fn Value.at(self, index: Int): Value?
pub fn Value.find(self, path: String): Value?      // `jobs[".setup"].script` (14.7)
pub fn Value.asText(self): String?
pub fn Value.asInt(self): Int?
pub fn Value.asFloat(self): Float?                 // también de un entero
pub fn Value.asBool(self): Bool?
pub fn Value.asDateTime(self): String?
pub fn Value.asArray(self): Array[Value]?
pub fn Value.asTable(self): Map[String, Value]?
impl Display for Value                             // una tabla como documento
~~~

- Cualquier tipo con `serialization.Encode`/`Decode` se lee y se escribe con la
  forma de 14.7: un record es una tabla y un array de records un array de tablas
  (`[[name]]`); un mapa dentro de otra lista es una tabla inline. Las fechas y
  horas de TOML son eventos `DateTime`, que `time.DateTime` lee y escribe; una
  fecha local es medianoche UTC.
- Un documento es una tabla, así que `encode` solo escribe records y mapas. TOML
  no tiene null: un campo `none` se omite, y un `none` en otro lugar es un error
  `Unsupported`.
- Los enteros de TOML son de 64 bits con signo: uno que no cabe en `Int` es un
  error `Unsupported` al escribirlo, y un `Range` al leerlo en un tipo más
  estrecho.
- Los errores de lectura llevan el camino, la línea y la columna del valor; los de
  escritura, el camino.

### 14.15 `std.cbor`

`std.cbor` lee y escribe el modelo de datos de CBOR de
[RFC 8949](https://www.rfc-editor.org/rfc/rfc8949.html) sobre un decodificador y
un codificador del runtime. Una entrada es un único data item: el trailing data
es un error.

~~~tondo
import std.cbor

let bytes = cbor.encode(packet, deterministic: true)
let back: Packet = cbor.decode(bytes)?
~~~

La superficie es la de `std.messagepack` (14.11) con estos nombres:

~~~tondo pseudocode
pub enum Value {
    Null                    // también `undefined`
    Bool(Bool)
    Int(Int)
    Float(Float)
    Text(String)
    Bytes(Array[Byte])
    DateTime(String)        // tags 0 y 1, como RFC 3339 en UTC
    Array(Array[Value])
    Map(Map[String, Value])
}
pub alias CborError = serialization.Error
pub alias UnknownFields = serialization.UnknownFields

pub type CborLimits = { maxNestingDepth: Int }
pub const CborLimits.Default: CborLimits                    // 128
pub fn decode[T: serialization.Decode](input: Array[Byte], unknownFields: UnknownFields = UnknownFields.Ignore,
    limits: CborLimits = CborLimits.Default): T ! CborError
pub fn encode[T: serialization.Encode](value: T, deterministic: Bool = false): Array[Byte]
pub fn parse(input: Array[Byte], limits: CborLimits = CborLimits.Default): Value ! CborError
// Value.isNull, get, at, find, asText, asInt, asFloat, asBool, asBytes,
// asDateTime, asArray y asMap, y `Display` como JSON
~~~

- Se leen los major types 0 a 7 con longitudes definidas e indefinidas; el texto
  debe ser UTF-8. Los tags 0 (texto RFC 3339) y 1 (segundos desde la época) son
  un `DateTime`; 2 y 3 son enteros, un `Number` cuando no caben en `Int`; cualquier otro tag se
  lee como el item que contiene. Los floats de 16, 32 y 64 bits se leen; un
  simple no asignado es un error. Un contenedor no puede anidarse más de
  `limits.maxNestingDepth` niveles, 128 por defecto.
- Las claves de un mapa son texto, o enteros leídos como sus dígitos. Un entero
  que no cabe en `Int` es un `Number`. Un entero escrito con `number` es un
  entero del formato si cabe en 64 bits, con o sin signo, y uno mayor lleva el
  tag 2 o 3.
- `encode` escribe la serialización preferida: cabeceras y floats en su forma
  más corta que conserva el valor, NaN como `f97e00`, longitudes definidas y un
  `DateTime` como tag 0. Con `deterministic`, además, las claves de cada mapa
  siguen el orden de sus codificaciones (RFC 8949, 4.2) y no pueden repetirse.
- Un `Encode` escrito a mano que declara otro número de elementos de los que
  escribe hace que `encode` haga pánico con lo ocurrido.
- Los errores de lectura llevan el camino y el byte donde ocurrieron.

### 14.16 `std.regex`

`std.regex` es el motor de expresiones regulares Unicode de Tondo, no un
dialecto Perl, un parser de glob ni una API de matching sobre bytes arbitrarios.
Opera sobre `String` UTF-8 y fija las tablas Unicode en 16.0.0, la misma versión
que usa la especificación del lenguaje. No normaliza, no consulta locale y no
trata grapheme clusters como una unidad de matching.

La sintaxis es un subconjunto cerrado y regular: literales, clases/rangos,
propiedades `\p`/`\P`, escapes, anchors, alternation, grupos capturantes y no
capturantes, captures con nombre y quantifiers greedy/lazy acotados. `\d`,
`\s`, `\w` y `\b` tienen definiciones Unicode explícitas. Los flags `i`, `m`,
`s` y `U` pueden escribirse en el patrón, para todo lo que sigue (`(?i)abc`) o
para un grupo (`(?i:abc)`), con el significado de las opciones del mismo
nombre; con `-` se quitan (`(?-i)`). Backreferences, look-around, recursion,
conditionals, código embebido, includes, clases dependientes de locale, otros
flags y matching de bytes inválidos se rechazan con un error de compilación; no
se reinterpretan silenciosamente.

`Regex.compile` produce un valor inmutable y reutilizable, que se copia sin
coste y puede compartirse entre tareas. Un patrón literal, sin interpolación,
se comprueba al compilar el programa con las mismas reglas: uno que no compila
es `E1909`, con el tipo de error y el byte donde está, así que el `?` de
`Regex.compile(r"\w+")?` no falla. `isMatch`, `isFullMatch`, `find`,
`findAll`, `replace` y `replaceAll` son síncronos y acotados; ninguno suspende.
`find` devuelve la primera coincidencia (`match` es una palabra reservada).
`findAll` implementa de forma perezosa `Iterator[RegexMatch ! RegexError]`:
emite como mucho un error y después queda agotado; las coincidencias anteriores
siguen siendo válidas. La selección usa el inicio más a la izquierda, las
alternativas en el orden del patrón y la prioridad greedy/lazy local de cada
quantifier. Las coincidencias no se solapan; tras una coincidencia vacía la
búsqueda avanza un escalar Unicode, y una coincidencia vacía donde terminó la
anterior se omite, igual en `findAll` que en `replaceAll`. Captures y spans usan
offsets UTF-8 semiabiertos en fronteras de escalar. Una capture cuya rama no
participó es `none`; la capture cero es la coincidencia completa.

El replacement solo admite `$0`, `$N`, `${name}` y `$$`; cualquier otro `$`, o
una capture que el patrón no tiene, es `InvalidReplacement` en su offset.
`replace` modifica la primera coincidencia y `replaceAll` todas las no
solapadas. `replaceWith` y `replaceAllWith` reemplazan con lo que una función
da para cada coincidencia, sin interpretar `$`, como `ReplaceAllStringFunc` de
Go. `Regex.escape(text)` da un patrón que encaja con ese texto literal.

```tondo
pub const RegexOptions.Default: RegexOptions
pub const RegexLimits.Default: RegexLimits
pub fn Regex.compile(pattern: String, options: RegexOptions = …, limits: RegexLimits = …): Regex ! RegexError
pub fn Regex.pattern(self): String
pub fn Regex.captureCount(self): Int
pub fn Regex.captureNames(self): Array[String]
pub fn Regex.isMatch(self, input: String): Bool ! RegexError
pub fn Regex.isFullMatch(self, input: String): Bool ! RegexError
pub fn Regex.find(self, input: String): RegexMatch? ! RegexError
pub fn Regex.findAll(self, input: String): RegexFindIterator ! RegexError
pub fn Regex.replace(self, input: String, replacement: String): String ! RegexError
pub fn Regex.replaceAll(self, input: String, replacement: String): String ! RegexError
pub fn Regex.replaceWith(self, input: String, replacement: fn(RegexMatch): String): String ! RegexError
pub fn Regex.replaceAllWith(self, input: String, replacement: fn(RegexMatch): String): String ! RegexError
pub fn Regex.escape(text: String): String
pub fn RegexMatch.capture(self, index: Int): RegexCapture?
pub fn RegexMatch.captureName(self, name: String): RegexCapture?
pub fn RegexSpan.slice(self, input: String): String ! RegexError
```

`RegexMatch` y `RegexCapture` tienen `span` y `text`. `RegexOptions` tiene
`caseInsensitive` (simple case folding de Unicode), `multiLine`,
`dotMatchesNewline`, `crlf` (con `multiLine`, `CRLF` es un solo fin de línea) y
`ungreedy`, todos `false` en `RegexOptions.Default` y en el valor por defecto de
`compile`; Unicode siempre está activo. `RegexLimits` y sus valores por defecto:

| Límite | Default | Se comprueba |
|---|---:|---|
| Límite | Default | Se comprueba | Si se supera |
|---|---:|---|---|
| `maxPatternBytes` | 64 KiB | antes de parsear | `PatternLimitExceeded` |
| `maxNestingDepth` | 128 | al parsear, sin gastar pila | `NestingLimitExceeded` |
| `maxCaptureGroups` | 256 | al parsear | `CaptureLimitExceeded` |
| `maxProgramStates` | 1 000 000 | al compilar: el programa ocupa hasta 16 bytes por estado | `ProgramLimitExceeded` |
| `maxInputBytes` | 16 MiB | antes de buscar | `InputLimitExceeded` |
| `maxMatches` | 1 000 000 | antes de emitir cada coincidencia | `MatchLimitExceeded` |
| `maxOutputBytes` | 64 MiB | al construir el reemplazo | `OutputLimitExceeded` |
| `maxReplacementBytes` | 64 KiB | antes de leer la plantilla | `ReplacementLimitExceeded` |

Si se alcanza un límite no se publica un valor parcial. `RegexError` tiene
`kind`, `phase` (`Compile`, `Match` o `Replace`), `offset`, el byte del patrón,
input o plantilla donde está el error o donde se superó el límite, y `limit`,
el límite superado, o 0. Un error de un límite se muestra con la frase de 7.4.1,
que nombra su campo de `RegexLimits`; los demás, como
`regex.<kind> at byte <offset> (<phase>)`. `RegexErrorKind` es
`InvalidSyntax`, `UnexpectedEnd`, `InvalidEscape`, `InvalidUnicodeScalar`,
`InvalidUnicodeProperty`, `InvalidClass`, `InvalidRange`, `InvalidQuantifier`,
`InvalidCaptureName`, `DuplicateCaptureName`, `UnsupportedFeature`,
`PatternLimitExceeded`, `ProgramLimitExceeded`, `InputLimitExceeded`,
`MatchLimitExceeded`, `ReplacementLimitExceeded`, `InvalidReplacement`,
`OutputLimitExceeded`, `InvalidBoundary`, `NestingLimitExceeded` o
`CaptureLimitExceeded`. La API no hace panic por input del usuario.

El motor es el crate `regex` de Rust, enlazado en el runtime: autómatas finitos
(PikeVM, DFA perezoso y un backtracker acotado con memoria de estados
visitados), con tiempo O(m·n) en el tamaño del programa y del input, sin
backtracking exponencial ni recursión en la pila del host. Antes de compilar,
`regex-syntax` valida el dialecto y da el tipo y el offset de cada error. Las
tablas Unicode son las de `regex-syntax` (16.0.0), fijadas por `Cargo.lock`.

### 14.17 `std.uuid`

`std.uuid` da los identificadores de RFC 9562: dieciséis bytes que se escriben
`8-4-4-4-12` en hexadecimal minúscula.

~~~tondo pseudocode
pub type Uuid
pub enum UuidError { InvalidText, WrongLength }

pub fn Uuid.v4(): Uuid
pub fn Uuid.v5(namespace: Uuid, name: String): Uuid
pub fn Uuid.v7(): Uuid
pub const Uuid.Nil: Uuid
pub const Uuid.NamespaceDns: Uuid
pub const Uuid.NamespaceUrl: Uuid
pub const Uuid.NamespaceOid: Uuid
pub const Uuid.NamespaceX500: Uuid
pub fn Uuid.parse(text: String): Uuid ! UuidError
pub fn Uuid.fromBytes(bytes: Array[Byte]): Uuid ! UuidError
pub fn Uuid.bytes(self): Array[Byte]
pub fn Uuid.version(self): Int
pub fn Uuid.compare(self, other: Uuid): Int
~~~

- `Uuid` es `Copy`, `Equatable` y `Key`, implementa `Ordered` por sus bytes como
  números sin signo, en orden de red, y `Display` lo escribe en minúsculas con
  guiones. En todo formato de `std.serialization` es ese texto, y se lee de él
  o de dieciséis bytes; un tipo con un campo `Uuid` deriva sus
  implementaciones.
- `v4` toma 122 bits de la entropía del sistema. `v5` es SHA-1 sobre los bytes
  del namespace seguidos del nombre: el mismo par da siempre el mismo UUID, que
  no es secreto. `v7` pone los milisegundos Unix UTC en los 48 bits altos y 74
  bits de entropía detrás, así que ordena por creación entre milisegundos
  distintos; no guarda contadores ni estado.
- `parse` acepta `8-4-4-4-12` en hexadecimal de cualquier caja, con o sin
  `urn:uuid:` delante; otra forma es `UuidError.InvalidText`. `fromBytes` exige
  dieciséis bytes. Ambos conservan UUIDs de cualquier versión o variante; los
  generadores solo producen la variante de RFC 9562.
- Un provider o generador (27.7 del lenguaje) puede usar `v5`, `parse` y el
  resto, pero no `v4` ni `v7`, que dan otro valor cada vez: llamarlos es
  `E2108`.

### 14.18 `std.log`

`std.log` escribe eventos estructurados, una línea por evento, en texto o JSON.
El logger de la ejecución está en el contexto `log.Context` (11.16 del
lenguaje): las funciones del módulo escriben con él, así que nadie tiene que
pasarlo, y un logger también se crea y se pasa como cualquier valor.

~~~tondo
import std.log

let logger = log.Logger(level: log.Level.Debug)
logger.info("server started", ["port": "8080"])
let request = logger.withFields(["request": "{id}"])
request.warn("slow query", ["table": "users", "took": "{elapsed}"])
// 2026-10-23T09:12:03.5Z WARN slow query request=42 table=users took=1.2s
~~~

Con el contexto, `main` pone el logger y un middleware sus campos, y el
código de debajo solo escribe:

~~~tondo pseudocode
fn main() {
    with log.Context { logger: some(log.Logger(format: log.Format.Json)) }
    app.listen(port: 8080)
}

fn tagged(request: http.Request, next: http.Handler): http.Reply {
    with log.Context { logger: some(log.current().withFields(["path": request.target])) }
    next(request)
}

fn find(id: Int): User ! NotFound {
    log.debug("looking up", ["id": "{id}"])    // con path y los campos @log
    ...
}
~~~

La superficie es:

~~~tondo pseudocode
pub enum Level { Trace, Debug, Info, Warn, Error }
pub enum Format { Text, Json }
pub type Logger

pub fn Logger(output: io.Writer? = none, level: Level = Level.Info,
    format: Format = Format.Text, timestamps: Bool = true): Logger
pub fn Logger.withFields(self, fields: Map[String, String]): Logger
pub fn Logger.isEnabled(self, level: Level): Bool
pub fn Logger.log(self, level: Level, message: String, fields: Map[String, String] = [:])
pub fn Logger.trace(self, message: String, fields: Map[String, String] = [:])
pub fn Logger.debug(self, message: String, fields: Map[String, String] = [:])
pub fn Logger.info(self, message: String, fields: Map[String, String] = [:])
pub fn Logger.warn(self, message: String, fields: Map[String, String] = [:])
pub fn Logger.error(self, message: String, fields: Map[String, String] = [:])
pub fn Logger.flush(self): Unit ! io.IoError

pub context Context = {
    logger: Logger? = none
}

pub fn current(): Logger
pub fn trace(message: String, fields: Map[String, String] = [:])
pub fn debug(message: String, fields: Map[String, String] = [:])
pub fn info(message: String, fields: Map[String, String] = [:])
pub fn warn(message: String, fields: Map[String, String] = [:])
pub fn error(message: String, fields: Map[String, String] = [:])
~~~

- Sin `output`, el logger escribe en la salida de error. Escribe los eventos de
  su nivel o superiores; `isEnabled` evita construir campos costosos.
- `withFields` da el mismo logger con más campos en cada evento; los campos de
  la llamada se añaden detrás y ganan en una clave repetida.
- `current` es `Context.logger`, o sin él un logger como `Logger()`, que
  escribe en la salida de error desde `Info`; `trace`, `debug`, `info`, `warn`
  y `error` del módulo escriben con `current()`.
- Cada evento, de cualquier logger, lleva también los campos `@log` de los
  contextos de la tarea (11.16 del lenguaje): detrás de los del logger y antes
  de los de la llamada, que ganan en una clave repetida.
- `Text` escribe `tiempo NIVEL mensaje clave=valor ...`, con el valor entre
  comillas y escapado como JSON si está vacío o tiene espacios, `=`, comillas o
  saltos de línea. `Json` escribe un objeto por línea con `time`, `level`,
  `message` y los campos, en ese orden.
- El tiempo es `time.utcNow()` en RFC 3339; `timestamps: false` lo omite, para
  salidas que se comparan en tests.
- Cada evento es una sola escritura en el stream, así que las líneas de tareas
  distintas no se mezclan. Un stream que falla pierde el evento sin interrumpir
  el programa; `flush` devuelve el error.

### 14.19 Reglas de rendimiento de codecs

Los codecs de datos:

- decodifican tipos estáticos directamente, sin DOM intermedio;
- escriben a buffers crecientes con reservas comprobadas o a `Writer`;
- utilizan vistas prestadas para tokens o bytes cuando su vida es local y
  segura;
- evitan transcoding cuando input y output ya son UTF-8 válido;
- mantienen fast paths para ASCII, búsqueda de caracteres especiales, varints y
  copias de bytes;
- mantienen frames/worklists explícitos para YAML, sin usar la pila recursiva del
  host ni expandir aliases sin presupuesto;
- mantienen frames/worklists explícitos para TOML, sin usar la pila recursiva
  del host ni una tabla de paths sin límite;
- mantienen frames/worklists explícitos para CBOR, validando breaks,
  longitudes indefinidas, tags y mapas arbitrarios sin consumir la pila
  recursiva del host;
- ejecutan `std.regex` con el crate `regex`, sin backtracking exponencial, con
  tablas Unicode fijadas y límites de programa, input, matches y output
  comprobados antes de publicar resultados;
- pueden usar SIMD o kernels nativos bajo las reglas de 11.6; y
- demuestran equivalencia mediante vectores oficiales, fuzzing diferencial,
  round trips, corpus adversario, implementaciones externas y comparación
  scalar/optimized. La identidad ejecutable de la conformance de codecs queda
  en `testing/stdlib-codec-conformance.json` y no se confunde con un round-trip
  contra el propio bridge.

Los benchmarks separan parse, validate, typed decode, dynamic decode, encode,
streaming y allocation. También miden profundidad hostil, strings con escapes,
maps grandes, unknown fields y chunks mínimos; optimizar el happy path no puede
convertir un input adversario en consumo no acotado.

### 14.20 `std.encoding`

`std.encoding` escribe datos binarios como texto y los lee de vuelta:

~~~tondo pseudocode
pub enum Base64Alphabet { Standard, Url }
pub enum EncodingError { InvalidCharacter(Int), Truncated, NotUtf8 }

pub fn base64Encode(bytes: Array[Byte], alphabet: Base64Alphabet = Base64Alphabet.Standard): String
pub fn base64Decode(text: String, alphabet: Base64Alphabet = Base64Alphabet.Standard): Array[Byte] ! EncodingError
pub fn hexEncode(bytes: Array[Byte]): String
pub fn hexDecode(text: String): Array[Byte] ! EncodingError
pub fn urlEncode(text: String): String
pub fn urlDecode(text: String): String ! EncodingError
pub fn htmlEscape(text: String): String
pub fn htmlUnescape(text: String): String
~~~

- Base64 sigue RFC 4648: `Standard` usa `+` y `/` y rellena con `=`; `Url` usa
  `-` y `_` y no rellena. Al leer, el relleno es opcional en ambos.
- `hexEncode` escribe dos dígitos minúsculos por byte; `hexDecode` acepta
  cualquier caja.
- `urlEncode` escribe cada byte del UTF-8 como `%XX` salvo letras, dígitos, `-`,
  `.`, `_` y `~` (RFC 3986), así que sirve para un segmento de path o un valor de
  query. `urlDecode` lee `%XX` y deja `+` como está.
- Un carácter que la codificación no usa es `InvalidCharacter` con su offset en
  bytes; un texto que acaba a mitad de un valor, `Truncated`; lo que `urlDecode`
  lee y no es UTF-8, `NotUtf8`.
- `htmlEscape` escribe `&`, `<`, `>`, `"` y `'` como `&amp;`, `&lt;`, `&gt;`,
  `&#34;` y `&#39;`, así que el texto va seguro en el contenido o en un atributo
  entre comillas de HTML. `htmlUnescape` lee las referencias con nombre de HTML5
  y las numéricas, y deja como está lo que no es una.

### 14.21 `std.hash`

`std.hash` calcula digests, HMAC (RFC 2104) y hashes no criptográficos:

~~~tondo pseudocode
pub type Digest
pub fn Digest.bytes(self): Array[Byte]
pub fn Digest.hex(self): String

pub fn md5(data: Array[Byte]): Digest
pub fn sha1(data: Array[Byte]): Digest
pub fn sha256(data: Array[Byte]): Digest
pub fn sha384(data: Array[Byte]): Digest
pub fn sha512(data: Array[Byte]): Digest
pub fn hmacSha256(key: Array[Byte], data: Array[Byte]): Digest
pub fn hmacSha512(key: Array[Byte], data: Array[Byte]): Digest

pub enum Algorithm { Md5, Sha1, Sha256, Sha384, Sha512 }
pub type Hasher
pub fn hasher(algorithm: Algorithm): Hasher
pub fn hmac(algorithm: Algorithm, key: Array[Byte]): Hasher
pub fn Hasher.update(self, data: Array[Byte])
pub fn Hasher.finish(self): Digest

pub fn fnv32(data: Array[Byte]): UInt32
pub fn fnv32a(data: Array[Byte]): UInt32
pub fn fnv64(data: Array[Byte]): UInt
pub fn fnv64a(data: Array[Byte]): UInt
pub fn xxhash64(data: Array[Byte], seed: UInt = 0): UInt
pub fn murmur3(data: Array[Byte], seed: UInt32 = 0): UInt128
~~~

- Dos `Digest` se comparan con `==` en un tiempo que no depende de dónde
  difieren, como todo `Array[Byte]` (14.34): comparar un HMAC recibido con el
  esperado es seguro.
- `Display` de un `Digest` es su hexadecimal minúsculo:
  `hash.sha256(text.bytes())` se interpola directamente. MD5 y SHA-1 existen
  para los formatos y protocolos que los nombran, como UUIDv5, Git o un
  `Content-MD5`; para seguridad se usa SHA-256 o más.
- Un `Hasher` calcula un digest o un HMAC por partes, sin tener los datos
  juntos: `update` con cada parte y `finish` dan lo mismo que la función de
  una vez sobre su concatenación, y después puede seguir recibiendo partes. Es
  un handle, como un `Writer`: sus copias comparten el cálculo.
- `fnv32`, `fnv32a`, `fnv64` y `fnv64a` son FNV-1 y FNV-1a; `xxhash64` es
  XXH64; y `murmur3` es MurmurHash3 x64 de 128 bits, con su primera mitad en
  los 64 bits altos. Dan los valores de sus implementaciones de referencia,
  así que coinciden con los de otros lenguajes. Son para repartir, muestrear o
  identificar, nunca para seguridad.

### 14.22 `std.random`

`std.random` da valores pseudoaleatorios de un generador explícito; no hay
estado global:

~~~tondo pseudocode
pub type Random
pub fn Random.seeded(seed: Int): Random
pub fn Random(): Random
pub fn Random.int[T: Integer](mut self, range: Range[T]): T
pub fn Random.float(mut self): Float
pub fn Random.bool(mut self): Bool
pub fn Random.bytes(mut self, count: Int): Array[Byte]
pub fn Random.shuffled[T](mut self, items: Array[T]): Array[T]
pub fn Random.choice[T](mut self, items: Array[T]): T?
pub fn entropy(count: Int): Array[Byte]
~~~

- El generador es SplitMix64: la misma semilla da los mismos valores en
  cualquier máquina. `Random()` toma la semilla de la entropía del sistema.
- `int` da cada valor del rango con la misma probabilidad, sin sesgo, en
  cualquier entero: `dice.int(1..=6)`, o `ids.int(1u64..=UInt64.Max)` para
  un id de 64 bits. Un rango vacío es un pánico. `float` da un valor de `[0, 1)` con 53 bits; `shuffled` es
  Fisher-Yates sobre una copia; `choice` da `none` sin elementos.
- El generador no sirve para secretos: claves, tokens y nonces usan
  `random.entropy(count)`, que lee la entropía del sistema.
- Un provider o generador (27.7 del lenguaje) puede usar `Random.seeded`, pero
  no `Random()` ni `entropy`: llamarlos es `E2108`.

### 14.23 `std.csv`

`std.csv` lee y escribe valores separados por comas (RFC 4180) registro a
registro, así que un archivo de cualquier tamaño pasa sin cargarse entero:

~~~tondo
let input = fs.open("sales.csv", fs.OpenMode.Read)?.reader()
for record in csv.records(input) {
    let sale = record?
    total += Int.parse(sale["amount"] ?? "0")?
}

let out = csv.Writer(fs.open("report.csv", fs.OpenMode.Write)?.writer())
out.write(["region", "total"])?
~~~

La superficie es:

~~~tondo pseudocode
pub enum CsvError {
    Malformed(Int, Int)            // línea y columna
    Unterminated(Int)              // línea donde empieza el campo
    FieldCount(Int, Int, Int)      // línea, campos de la cabecera y del registro
    Io(io.IoError)
}

pub type Rows                      // Iterator[Array[String] ! CsvError]
pub type Records                   // Iterator[Map[String, String] ! CsvError]
pub type Writer

pub fn rows(input: io.Reader, separator: Char = ','): Rows
pub fn records(input: io.Reader, separator: Char = ','): Records
pub fn parse(text: String, separator: Char = ','): Array[Array[String]] ! CsvError
pub fn parseRecords(text: String, separator: Char = ','): Array[Map[String, String]] ! CsvError
pub fn Writer(output: io.Writer, separator: Char = ','): Writer
pub fn Writer.write(self, fields: Array[String]): Unit ! io.IoError
pub fn format(rows: Array[Array[String]], separator: Char = ','): String
pub fn formatRecords(records: Array[Map[String, String]], separator: Char = ','): String
~~~

- `rows` y `records` leen un registro cada vez que se les pide; `parse` y
  `parseRecords` leen un texto entero con ellos. En `records` el primer
  registro es la cabecera, y cada registro es un mapa de sus nombres a sus
  campos, en el orden de la cabecera.
- Un campo entre comillas puede contener el separador, comillas dobladas
  (`""`) y saltos de línea. Se acepta `\n` o `\r\n` entre registros, se saltan
  las líneas vacías y se quita el BOM UTF-8 del principio.
- Una comilla dentro de un campo que no empieza con ella, o texto tras una
  comilla de cierre, es `Malformed`; un campo entre comillas que no se cierra,
  `Unterminated`; en `records`, un registro con otro número de campos que la
  cabecera, `FieldCount`. Tras un error, el iterador no da más registros.
- `Writer.write` y `format` escriben una línea terminada en `\n` por registro y
  ponen entre comillas el campo que contiene el separador, una comilla o un
  salto de línea. `formatRecords` escribe como cabecera los nombres del primer
  registro.

### 14.24 `std.http`

`std.http` es un cliente HTTP/1.1 y HTTP/2 sobre TLS. Una petición espera
como cualquier llamada (sección 9): la tarea no ocupa un worker mientras la red
trabaja, así que muchas tareas pueden tener peticiones en curso.

~~~tondo
import std.http

let user: User = http.get("https://api.example.com/users/42")?.json()?

let github = http.Client(
    baseUrl: "https://api.github.com",
    headers: ["Authorization": "Bearer {token}"],
    timeout: time.seconds(30),
)
let repo: Repo = github.get("/repos/acme/tondo", query: ["ref": "main"])?.json()?
github.post("/upload", body: http.Body.multipart([
    http.Part.field("title", "Report"),
    http.Part.file("report", path: "report.pdf"),
]))?

for event in github.post("/v1/chat", body: http.Body.json(prompt))?.events() {
    console.print(event?.data)
}
~~~

La superficie es:

~~~tondo pseudocode
pub enum HttpError {
    InvalidUrl(String)
    Connect(String)
    Listen(String)
    Timeout
    Status(Response)
    Body(String)
    Protocol(String)
    TooLarge(Int)             // el cuerpo pasó `ClientLimits.maxBodyBytes`
}

pub type Client
pub type ClientLimits = { maxBodyBytes: Int }
pub const ClientLimits.Default: ClientLimits                // 2 GiB
pub fn Client(baseUrl: String = "", headers: Map[String, String] = [:],
    timeout: time.Duration? = none, connectTimeout: time.Duration? = none,
    redirects: Int = 10, trust: String? = none, socket: String? = none, cookies: Bool = false,
    identity: Tls? = none, limits: ClientLimits = ClientLimits.Default): Client
pub fn Client.get(self, url: String, query: Map[String, String] = [:],
    headers: Map[String, String] = [:], timeout: time.Duration? = none): Response ! HttpError
pub fn Client.head(...)                       // como get
pub fn Client.delete(...)                     // como get
pub fn Client.post(self, url: String, body: Body? = none, query: Map[String, String] = [:],
    headers: Map[String, String] = [:], timeout: time.Duration? = none): Response ! HttpError
pub fn Client.put(...)                        // como post
pub fn Client.patch(...)                      // como post
pub fn Client.request(self, method: String, url: String, body: Body? = none, ...): Response ! HttpError
pub fn Client.use(mut self, hook: fn(ClientRequest, fn(ClientRequest): Response ! HttpError): Response ! HttpError)
pub type ClientRequest = {
    method: String
    url: String
    headers: Map[String, String]
    body: Body?
}
pub fn get(url: String, ...): Response ! HttpError   // y head, delete, post, put, patch

pub type Body
pub fn Body.text(text: String, contentType: String = "text/plain; charset=utf-8"): Body
pub fn Body.bytes(bytes: Array[Byte], contentType: String = "application/octet-stream"): Body
pub fn Body.json[T: serialization.Encode](value: T): Body
pub fn Body.form(fields: Map[String, String]): Body
pub fn Body.multipart(parts: Array[Part]): Body
pub fn Body.stream(input: io.Reader, length: Int? = none,
    contentType: String = "application/octet-stream"): Body

pub type Part
pub fn Part.field(name: String, value: String): Part
pub fn Part.file(name: String, path: String, contentType: String = ""): Part
pub fn Part.bytes(name: String, bytes: Array[Byte], fileName: String, contentType: String = ""): Part
pub fn Part.stream(name: String, input: io.Reader, fileName: String,
    contentType: String = "", length: Int? = none): Part

pub type Response
pub fn Response.status(self): Int
pub fn Response.reason(self): String
pub fn Response.url(self): String
pub fn Response.version(self): String
pub fn Response.header(self, name: String): String?
pub fn Response.headerValues(self, name: String): Array[String]
pub fn Response.headers(self): Map[String, String]
pub fn Response.cookie(self, name: String): String?
pub fn Response.cookies(self): Map[String, String]
pub fn Response.text(self): String ! HttpError
pub fn Response.bytes(self): Array[Byte] ! HttpError
pub fn Response.json[T: serialization.Decode](self): T ! HttpError
pub fn Response.body(self): io.Reader
pub fn Response.limitBody(self, bytes: Int): Response
pub fn Response.lines(self): Lines            // Iterator[String ! HttpError]
pub fn Response.events(self): Events          // Iterator[Event ! HttpError]
pub fn Response.copyTo(self, output: io.Writer): Int ! HttpError
pub type Event = { event: String, data: String, id: String? }

pub enum Message { Text(String), Binary(Array[Byte]) }
pub type WebSocket                            // Iterator[Message ! HttpError]
pub fn WebSocket.connect(url: String, headers: Map[String, String] = [:],
    timeout: time.Duration? = none): WebSocket ! HttpError
pub fn WebSocket.send(self, message: Message): Unit ! HttpError
pub fn WebSocket.sendText(self, text: String): Unit ! HttpError
pub fn WebSocket.sendBytes(self, bytes: Array[Byte]): Unit ! HttpError
pub fn WebSocket.receive(self): Message? ! HttpError
pub fn WebSocket.close(self): Unit ! HttpError
~~~

- No hay cliente global. Las funciones del módulo abren una conexión por
  petición; un `Client` guarda sus conexiones para las siguientes, y su
  `baseUrl` y sus cabeceras van con cada petición, cuyas cabeceras ganan.
  `query` se añade a la URL codificado como en `encoding.urlEncode`. Con
  `socket`, cada petición va por ese socket Unix (14.4.6) en vez de por la red,
  y la URL solo da el path y la cabecera `Host`:
  `http.Client(baseUrl: "http://agent", socket: "/var/run/datadog/apm.socket")`.
- Una URL absoluta de una petición o de `WebSocket.connect` escribe la
  autoridad tras `//`. También en una redirección, una autoridad ambigua,
  un host con escapes de porcentaje o una IPv4 que no esté escrita como
  cuatro números decimales sin ceros iniciales dan `HttpError.InvalidUrl`
  antes de conectar a ese destino. Se admiten nombres internacionales,
  IPv6 entre corchetes y redirecciones relativas sin autoridad.
- `Client.use` añade un hook que rodea cada petición del cliente, como el
  middleware de un servidor rodea sus rutas: recibe la petición, con su
  método, su URL final, con la base y la query, sus cabeceras, las del cliente
  y las suyas, y su cuerpo, y `next`, que la envía. Puede cambiarla
  (`next(request with { headers: ... })`), medir lo que tarda, ver su
  respuesta o su error, o responder sin enviarla. El primero añadido es el
  exterior. Las redirecciones ocurren dentro de `next`, y un estado de 400 o
  más llega como `HttpError.Status`. Es lo que necesita un tracer para
  propagar su contexto y anotar cada llamada:

  ```tondo
  var client = http.Client(baseUrl: "https://api.example.com")
  client.use((request, next) {
      let started = time.now()
      var headers = request.headers
      headers["traceparent"] = span.header()
      let outcome = next(request with { headers: headers })
      span.finish(request.method, started.elapsed())
      outcome?
  })
  ```
- Con `cookies`, el cliente guarda las cookies que le dan las respuestas y las
  envía con las peticiones siguientes, como un navegador: a su dominio y su
  path, mientras no caducan, y las `Secure` solo por HTTPS. `Response.cookie` y
  `cookies` leen las que da una respuesta, decodificadas como las de
  `Request.cookie`.
- Una petición devuelve la respuesta cuando llega su cabecera. Un estado de
  400 o más es `HttpError.Status`, que lleva la respuesta para leer su cuerpo;
  así `http.get(url)?.json()?` es correcto sin comprobar el estado.
- El cuerpo llega mientras se lee, una sola vez: entero con `text`, `bytes` o
  `json`, que decodifica mientras llega; como `io.Reader` con `body`; por líneas
  con `lines`; como Server-Sent Events con `events`; o hacia un stream con
  `copyTo`. Una segunda lectura falla con `HttpError.Body`, que dice que se
  guarde lo que dio la primera. `Display` de una respuesta es su estado:
  `200 OK`.
- `text` y `lines` leen el texto en el `charset` de su `Content-Type`: UTF-8
  si no nombra ninguno, y Windows-1252 para `windows-1252` y para las
  etiquetas de Latin-1 y ASCII (`iso-8859-1`, `latin1`, `us-ascii`), como los
  navegadores. Con otro charset, o con bytes que no son el UTF-8 que esperan,
  fallan con `HttpError.Body`, que dice que se lean sus bytes con `bytes`.
  `events` lee UTF-8, como manda Server-Sent Events.
- `Body.json` usa `std.json`, cuyas implementaciones automáticas existen para
  los tipos del programa en cuanto este importa `std.http`. `Body.stream` y
  `Part.stream` leen el stream mientras envían; sin `length`, el cuerpo va por
  chunks. `Part.file` lee el archivo mientras envía, con su nombre y el content
  type de su extensión.
- La conexión negocia HTTP/2 por ALPN cuando el servidor lo ofrece, sigue hasta
  `redirects` redirecciones, descomprime gzip, deflate y brotli y respeta los
  proxies del entorno. TLS confía en los certificados raíz del sistema y, si el
  sistema no tiene ninguno, en los de Mozilla.
- `timeout` limita la petición entera, incluido el cuerpo; `connectTimeout`,
  solo la conexión. Una tarea cancelada abandona su petición.
- Una petición que ningún servidor empezó va otra vez, una sola, por otra
  conexión y dentro del mismo `timeout`: la que iba por una conexión guardada
  que se cerró antes de enviarla, con cualquier cuerpo, y la que un servidor
  HTTP/2 rechazó sin procesarla (`REFUSED_STREAM`), si su cuerpo no es un
  stream ni un formulario. Una que el servidor pudo empezar da su error, y
  repetirla es del programa.
- `limits` acota lo que `text()`, `bytes()` y `json()` leen entero de una
  respuesta: más de `maxBodyBytes` bytes, contados una vez deshecho su
  `Content-Encoding`, es `TooLarge(maxBodyBytes)`, también cuando unos pocos
  bytes comprimidos crecen al descomprimirse, que se cortan al llegar al
  límite y no después. `Response.limitBody(bytes)` lo cambia para una
  respuesta, antes de leerla, como `Request.limitBody` en un servidor;
  `body()`, `lines()` y `events()` leen según pide el programa, sin límite.
- `WebSocket.connect` abre una conexión de RFC 6455, con TLS para `wss://`, y
  `timeout` limita su handshake. Una tarea puede enviar mientras otra recibe;
  los pings se contestan solos. `receive` da el siguiente mensaje de texto o
  binario, o `none` cuando la conexión se cerró, y recorrer el socket con `for`
  recibe hasta entonces. `Display` de un mensaje es su texto, o `3 bytes`.

~~~tondo
let socket = http.WebSocket.connect("wss://example.com/chat")?
socket.sendText("hola")?
for message in socket {
    match message? {
        http.Message.Text(text) => console.println(text)
        http.Message.Binary(bytes) => save(bytes)
    }
}
~~~
- `trust` da autoridades en las que el cliente confía además de las del
  sistema, como la CA de una empresa o de desarrollo: la ruta de un archivo
  PEM o su texto. `identity` es el certificado que muestra al servidor que lo
  pide, como hace TLS mutuo (14.4.6).
- Un provider o generador no puede importar `std.http` (`E2108`).

#### 14.24.1 Servidores

Un `App` reúne rutas, middleware y documentación; `listen` sirve hasta que su
tarea se cancela y `start` sirve en una tarea propia y devuelve el `Server`.
`listen` es `start` y después `Server.wait`: un programa que necesita saber su
puerto, o que ya escucha, que es haber vuelto `start`, los llama él.
Cada petición se atiende en una tarea, así que un handler puede esperar sin
bloquear a los demás.

~~~tondo
var app = http.App()
app.get("/users/:id", (request) {
    let id = request.intParam("id")?            // 400 si no es un entero
    match users.find(id) {
        some(user) => http.Reply.json(user)
        none => fail http.Problem.notFound("no user {id}")
    }
})
app.post("/users", (request) {
    let input: NewUser = request.json()?        // 400 si no es un NewUser
    http.Reply.json(users.add(input), status: 201)
})
app.use((request, next) {
    let reply = next(request)?
    reply.header("x-served-by", "tondo")
})
app.files("/downloads", fs.disk("public"))      // GET y HEAD con rangos
app.files("/", Site)                            // los de embed.files (14.27)
app.uploads("/downloads", "public")             // PUT reanudable y POST multipart
app.listen(port: 8080)?
~~~

La superficie es:

~~~tondo pseudocode
pub type Problem = { status: Int, message: String, violations: Array[serialization.Violation] }
pub fn Problem.invalid(violations: Array[serialization.Violation]): Problem   // 422
pub fn Problem(status: Int, message: String): Problem
pub fn Problem.badRequest(message: String): Problem
pub fn Problem.unauthorized(message: String = "authentication is required"): Problem
pub fn Problem.forbidden(message: String = "this is not allowed"): Problem
pub fn Problem.notFound(message: String = "not found"): Problem
pub fn Problem.conflict(message: String): Problem
pub fn Problem.from[E: Display](error: E): Problem          // 500

pub type Request
pub fn Request.method(self): String
pub fn Request.path(self): String
pub fn Request.rawQuery(self): String
pub fn Request.host(self): String
pub fn Request.scheme(self): String
pub fn Request.url(self): url.Url
pub fn Request.route(self): String?
pub fn Request.version(self): String
pub fn Request.remoteAddress(self): String
pub fn Request.clientIp(self): String
pub fn Request.clientCertificate(self): crypto.Certificate?
pub fn Request.cookie(self, name: String): String?
pub fn Request.cookies(self): Map[String, String]
pub fn Request.param(self, name: String): String
pub fn Request.intParam(self, name: String): Int ! Problem
pub fn Request.query(self, name: String): String?
pub fn Request.queryValues(self, name: String): Array[String]
pub fn Request.intQuery(self, name: String): Int? ! Problem
pub fn Request.floatQuery(self, name: String): Float? ! Problem
pub fn Request.boolQuery(self, name: String): Bool? ! Problem      // true o false
pub fn Request.queryAs[T: serialization.Decode](self): T ! Problem
pub fn Request.header(self, name: String): String?
pub fn Request.headerValues(self, name: String): Array[String]
pub fn Request.headers(self): Map[String, String]
pub fn Request.limitBody(self, bytes: Int): Request
pub fn Request.text(self): String ! Problem
pub fn Request.bytes(self): Array[Byte] ! Problem
pub fn Request.json[T: serialization.Decode](self): T ! Problem
pub fn Request.form(self): Map[String, String] ! Problem
pub fn Request.formAs[T: serialization.Decode](self): T ! Problem
pub fn Request.uploads(self): Uploads                       // Iterator[Upload ! Problem]
pub fn Request.body(self): io.Reader
pub fn Request.saveTo(self, path: String): Int ! Problem
pub fn Request.withBody(self, body: Array[Byte]): Request
pub fn Request.withHeader(self, name: String, value: String?): Request
pub type Upload                                             // name, fileName, contentType
pub fn Upload.text(self): String ! Problem
pub fn Upload.bytes(self): Array[Byte] ! Problem
pub fn Upload.saveTo(self, path: String): Int ! Problem
pub type UploadedFile = { name: String, fileName: String, contentType: String, bytes: Array[Byte] }

pub type Reply
pub fn Reply.text(text: String, status: Int = 200): Reply
pub fn Reply.html(html: String, status: Int = 200): Reply
pub fn Reply.json[T: serialization.Encode](value: T, status: Int = 200): Reply
pub fn Reply.bytes(bytes: Array[Byte], contentType: String = "application/octet-stream", status: Int = 200): Reply
pub fn Reply.stream(input: io.Reader, contentType: String = "application/octet-stream", status: Int = 200,
    trailers: Trailers? = none): Reply
pub type Trailers
pub fn Trailers(): Trailers
pub fn Trailers.set(self, name: String, value: String)
pub fn Trailers.all(self): Map[String, String]
pub fn Reply.file(path: String, download: String? = none): Reply
pub fn Reply.events(events: Receiver[Event]): Reply
pub fn Reply.redirect(url: String, status: Int = 302): Reply
pub fn Reply.empty(status: Int = 204): Reply
pub fn Reply.notFound(): Reply
pub fn Reply.problem(problem: Problem): Reply
pub fn Reply.header(self, name: String, value: String): Reply
pub fn Reply.addHeader(self, name: String, value: String): Reply
pub fn Reply.withStatus(self, status: Int): Reply
pub fn Reply.withBody(self, bytes: Array[Byte]): Reply
pub fn Reply.cookie(self, name: String, value: String, maxAge: time.Duration? = none,
    path: String = "/", domain: String = "", secure: Bool = false, httpOnly: Bool = true,
    sameSite: SameSite = SameSite.Lax): Reply
pub enum SameSite { Lax, Strict, None }
pub fn Reply.status(self): Int
pub fn Reply.headers(self): Map[String, String]
pub fn Reply.body(self): Array[Byte]?

pub type App
pub fn App(): App
pub fn App.get(mut self, path: String, handler: fn(Request): Reply ! Problem)   // y post, put, patch, delete
pub fn App.route(mut self, method: String, path: String, handler: fn(Request): Reply ! Problem, operation: String = "")
pub fn App.use(mut self, middleware: fn(Request, fn(Request): Reply ! Problem): Reply ! Problem)
pub fn App.accessLog(mut self, output: io.Writer? = none)
pub fn App.trustProxies(mut self, networks: ...net.Network)
pub fn App.mount(mut self, prefix: String, other: App)
pub fn App.files(mut self, prefix: String, files: fs.FileSystem, listing: Bool = false)
pub fn App.uploads(mut self, prefix: String, directory: String)
pub fn App.websocket(mut self, path: String, handler: fn(Request, WebSocket): Unit ! HttpError)
pub fn App.grpc[S: GrpcService](mut self, service: S)
pub trait GrpcService { fn serveOn(self, app: mut App) }
pub fn App.compress(mut self, minimum: Int = 1024)
pub fn App.cors(mut self, origins: Array[String], headers: Array[String] = [],
    exposed: Array[String] = [], credentials: Bool = false, maxAge: time.Duration = time.seconds(600))
pub fn App.openApi(mut self, path: String = "/openapi.json", title: String = "API", version: String = "1.0")
pub fn App.listen(self, port: Int = 8080, host: String = "0.0.0.0", tls: Tls? = none,
    socket: String? = none, limits: ServerLimits = ServerLimits.Default,
    grace: time.Duration = time.seconds(30)): Unit ! HttpError
pub fn App.start(self, port: Int = 0, host: String = "127.0.0.1", tls: Tls? = none,
    socket: String? = none, limits: ServerLimits = ServerLimits.Default): Server ! HttpError
pub type ServerLimits = { maxBodyBytes: Int, maxHeadBytes: Int, headTimeout: time.Duration,
    bodyTimeout: time.Duration, replyTimeout: time.Duration }
pub const ServerLimits.Default: ServerLimits                // 10 MiB, 64 KiB, 30 s
pub fn App.client(self): Client
pub fn mediaType(path: String): String
pub fn proxy(target: String, strip: String = "", client: Client? = none): fn(Request): Reply ! Problem
pub type Server
pub fn Server.address(self): String
pub fn Server.url(self): String
pub fn Server.stop(self, grace: time.Duration = time.seconds(30))
pub fn Server.wait(self, grace: time.Duration = time.seconds(30))
pub alias Tls = net.Tls
pub alias TlsVersion = net.TlsVersion
~~~

- `App.client()` es un `Client` cuyas peticiones atiende la app en el mismo
  proceso: la app sirve en un socket Unix propio, sin puerto, y el cliente
  envía ahí. Una prueba pide con él lo mismo que a un servidor:
  `app.client().get("/users/1")?.json[User]()?`.
- `proxy(target)` es un handler que reenvía cada petición a `target`, como un
  proxy inverso, y devuelve su respuesta: el método, el path y la query, las
  cabeceras y el cuerpo, cada cuerpo en streaming. El path pierde antes
  `strip`; `X-Forwarded-For`, `X-Forwarded-Host` y `X-Forwarded-Proto` dicen
  quién pidió; las cabeceras de una conexión no pasan; un destino que no
  responde es `502`. `client` envía las peticiones con sus hooks (`use`), así
  que lo que un proxy envía se observa como cualquier petición.
- `mediaType` es el tipo de medio que dice el nombre de un archivo, el que
  envía `App.files`: `text/css` para `site.css`, y
  `application/octet-stream` si no dice ninguno.
- `Request.json[T]()` responde `422` a un cuerpo cuyo valor rompe las reglas
  de su tipo (14.35), con cada violación en `errors`, una extensión de RFC
  9457: `{"path": "age", "message": "must be at least 18"}`.
- `Request.queryAs[T]()` lee la query en un `T`, y `formAs[T]()` los campos de
  un formulario URL-encoded: cada campo, del parámetro de su nombre sin
  distinguir mayúsculas, `_` ni `-`, así que `page_size` llena `pageSize`; una
  lista, de un nombre que se repite o de un solo valor; cada valor, como texto
  que cualquier escalar lee. Un campo que falta y no es opcional, o un valor
  que no se lee, es `400` con el nombre del parámetro; un valor que rompe las
  reglas de su tipo, `422` como en `json`. `headerValues` da cada valor de una
  cabecera repetida, en orden.
- `formAs[T]()` lee también un formulario `multipart/form-data`: sus partes de
  texto como los campos de uno URL-encoded, y cada fichero en el campo de su
  nombre de tipo `UploadedFile`, `UploadedFile?` o `Array[UploadedFile]`, en
  memoria, dentro del límite del cuerpo; `uploads` lee las partes una a una,
  para ficheros que no caben en memoria.
- Una ruta es un método y un path cuyos segmentos `:nombre` son parámetros y
  cuyo último puede ser `*nombre`, el resto del path. Un parámetro ocupa su
  segmento entero y se nombra como un binding: `/files/:name.:ext` es un error
  de compilación en un path literal, y un pánico al añadirlo si se calcula; un
  `:` dentro de un segmento, como `/items:batch`, es texto. Añadir otra vez una
  ruta del mismo método y path, que no respondería nunca, es un pánico; `/foo/`
  es el mismo path que `/foo`. Entre las rutas que
  encajan gana la de más segmentos fijos, así que `/users/me` gana a
  `/users/:id`; `HEAD` usa la ruta `GET`. Una ruta de método `"*"` toma
  cualquiera, y una del método de la petición le gana. Un path sin ruta es
  `404`, y uno con rutas de otros métodos, `405` con `Allow`. Los parámetros
  llegan decodificados.
- `Request.route()` es la plantilla de la ruta que atiende la petición, como se
  registró y con el prefijo de `mount`: `/users/:id` para `GET /users/42`;
  `none` si ninguna la atiende. El servidor elige la ruta antes de llamar al
  middleware, así que este ya la ve antes de `next`. Es el nombre de la
  petición para un tracer o una métrica, que no crece con cada valor de un
  parámetro como el path.
- Con `socket`, `listen` y `start` atienden en ese socket Unix (14.4.6) en vez
  de en un puerto, y `Server.address()` es su path.
- `Request.rawQuery()` es la query como llegó, sin `?` ni decodificar.
  `host()` es el host al que se dirigió la petición, con su puerto si lo
  escribió: la cabecera `Host`, o `:authority` en HTTP/2. `scheme()` es
  `https` si el servidor escucha con TLS y `http` si no. Tras un proxy de una
  red de confianza (`App.trustProxies`), `X-Forwarded-Host` y
  `X-Forwarded-Proto` dan el host y el esquema que vio el cliente; sin
  `trustProxies` no se cree a esas cabeceras. `url()` reúne las cuatro partes
  en un `url.Url` (14.28), con el path decodificado.
- `Reply.stream` envía lo que lee de un `io.Reader` mientras lo lee, por
  chunks. Con un `io.pipe` (10.3), el handler devuelve el reader y una tarea
  escribe la respuesta mientras se envía:

  ```tondo
  app.get("/progress", (request) {
      let (out, body) = io.pipe()
      spawn detached work(out)                  // escribe y cierra al terminar
      http.Reply.stream(body, contentType: "text/plain")
  })
  ```

  Con `trailers`, los que estén puestos cuando el stream termine van detrás
  de sus últimos bytes, en HTTP/2; la tarea que escribe los pone antes de
  cerrar el writer. Así envía gRPC su status.
- `App.grpc` sirve un servicio de gRPC, que `std.grpc` hace de un `service`
  de un archivo `.proto` (14.41), junto a las demás rutas de la aplicación.
- `Request.clientIp()` es la dirección IP del cliente, sin puerto. Tras un
  proxy o un balanceador, la conexión llega de él, y la dirección del cliente
  viene en `X-Forwarded-For`, que cualquier cliente puede escribir. Por eso
  `App.trustProxies` nombra las redes de los proxies propios: cuando la
  conexión viene de una de ellas, la dirección es la última de
  `X-Forwarded-For` que no es de esas redes, o `X-Real-Ip`, como `ClientIP` de
  Gin. Sin `trustProxies` no se cree a ninguna cabecera, y es la dirección de
  la conexión.
- `Request.clientCertificate()` es el certificado que mostró el cliente,
  cuando el servidor lo exige con `clients` en su `Tls`: quién es, por su
  sujeto o sus nombres (14.34).
- `Request.cookie(name)` y `cookies()` leen las cookies que envía el cliente, y
  `Reply.cookie` añade una a la respuesta, con `Set-Cookie`: `maxAge` cero la
  borra, y sin `maxAge` dura lo que la sesión del navegador; `httpOnly` la
  oculta al JavaScript de la página y `secure` la envía solo por HTTPS. El
  valor se escribe con `encoding.urlEncode` y se lee con `urlDecode`, como hace
  Gin, así que cualquier texto cabe en una cookie.
- Un handler devuelve una `Reply` o falla con un `Problem`, que el servidor
  envía como `application/problem+json` (RFC 9457). Con un estado de 500 o más
  el cliente solo ve `internal server error` y el mensaje va a la salida de
  error. Los helpers de `Request` fallan con un `Problem` 400 que explica qué
  falta, así que `?` basta para validar la entrada.
- El servidor ejecuta cada petición dentro de un `recover` (15.9 del
  lenguaje). Un handler o un middleware que entra en pánico responde `500`
  como un `Problem` de 500, el informe del pánico va a la salida de error con
  el método y el path de la petición en su `data`, y el servidor sigue
  atendiendo las demás. Los pánicos que no se recuperan (15.9) terminan el
  programa igual que en cualquier otro sitio. `Request.text` lee el
  `charset` como `Response.text`.
- El cuerpo de una petición se lee una vez, según llega, con `bytes`, `text`,
  `json`, `form`, `formAs`, `uploads`, `body` o `saveTo`; leerlo otra vez es
  un pánico que dice cómo pasarlo: un middleware que lo lee lo da con
  `next(request.withBody(bytes))`, y el handler lo lee de nuevo de esos
  bytes, también por partes. `form` lee un formulario URL-encoded: un cuerpo
  `multipart/...` responde `415` y se lee con `formAs` o por partes con
  `uploads`.
- `withHeader(name, value)` da la petición con esa cabecera en lugar de los
  valores que tenía, sin mirar mayúsculas, o sin ella con `none`. Un
  middleware que descomprime el cuerpo la usa con `withBody`:
  `next(request.withBody(plain).withHeader("Content-Encoding", none))`, y así
  `http.proxy` no envía un texto plano marcado como `gzip`.
- El middleware rodea las rutas de su app y la respuesta a los paths sin ruta;
  el primero añadido es el exterior. `mount` añade las rutas de otra app bajo
  un prefijo, con el middleware de esa app solo alrededor de ellas.
- `App.accessLog` escribe en la salida de error, o en `output`, una línea por
  cada petición que atiende la app: el método, el path sin la query, con cada
  byte fuera de ASCII escrito como `%XX`, así que la línea no lleva caracteres
  de control, el estado que envió el servidor y el tiempo desde que una tarea
  toma la petición hasta que su respuesta está lista, medido con el reloj
  monotónico (14.3) y redondeado a microsegundos: `GET /files 200 480µs`. El
  estado es el que recibe el cliente, también el `404` o el `405` de un path
  sin ruta, el `500` de un pánico o de un estado que no es válido, los `206`,
  `304` y `416` de un archivo y el `101` de un WebSocket; si el cliente se fue,
  o el servidor cerró la conexión, antes de la respuesta, la línea lleva `-`.
  Una respuesta que sigue enviándose, como un stream o un archivo, está lista
  cuando su estado y sus cabeceras pasan a la conexión; la de `Reply.events`,
  cuando terminan sus eventos. El registro está fuera del middleware, así que
  ve lo que el servidor envía de verdad. La tarea que atiende la petición
  escribe su línea: una `output` que tarda retrasa la respuesta y las
  peticiones siguientes de su conexión, y si la petición se cancela mientras
  espera, su línea se pierde. Vale para `listen`, `start` y `client`; el de una
  app montada con `mount` no cuenta.
- Sin `accessLog`, el servidor no trabaja para el registro en ninguna
  petición: elige al empezar a servir cómo las atiende, y sin registro no
  comprueba nada, no lee el reloj, no reserva memoria ni escribe.
- `Reply.file` envía un archivo con el content type de su extensión, `ETag` y
  `Last-Modified`. Responde a `Range` (también `bytes=-n`) con `206` y la parte
  pedida, así que una descarga se reanuda, a `If-None-Match` y
  `If-Modified-Since` con `304`, y a un rango fuera del archivo con `416`;
  `If-Range` mantiene el rango solo si el archivo no cambió. `download` lo
  envía como adjunto con ese nombre. `App.files` sirve así los archivos de un
  árbol de `std.fs` (10.5), sin dejar salir de él un path con `..` (`403`)
  ni por un enlace (`404`, como lo que no está; 10.5): los de un directorio
  del disco desde el disco, y los de otro árbol, como `embed.files` (14.27),
  desde la memoria, con un `ETag` de su contenido, `304`, rangos y `416`. El
  path de una carpeta, o de un enlace a una de dentro, responde con su
  `index.html`, si lo tiene; con `listing`, con una página HTML de sus entradas, primero
  las carpetas, cada una con un enlace para abrirla y cada archivo con su
  tamaño y un enlace para descargarlo; y si no, es `404`.
- `App.uploads` recibe archivos en una carpeta: `PUT` escribe el cuerpo en ese
  archivo, desde el byte que diga `Content-Range: bytes inicio-fin/total`, así
  que una subida se reanuda tras un `HEAD` que dice cuánto llegó. Un `PUT` sobre
  un archivo que existe escribe en él: uno cortado deja lo que llegó, y el que no
  deba perder el anterior se sube con otro nombre. `POST` con un
  formulario multipart guarda cada parte con archivo bajo esa carpeta con su
  nombre. Lo que escribe queda dentro de la carpeta, como lo que `App.files`
  sirve: un path con `..` es `403`, y uno que un enlace sacaría de ella, `404`
  (10.5). Ambos responden con el JSON de lo escrito, una lista de `Saved`
  (`path` y `size`) que un cliente lee con `json[Array[http.Saved]]()`, `201`
  para un archivo nuevo.
- `Reply.events` envía cada `Event` del canal como Server-Sent Events hasta que
  el canal se cierra o el cliente se va. `App.websocket` acepta WebSockets en
  un path y el handler habla con cada uno hasta que termina, con la petición
  que lo abrió y dentro de los contextos que puso el middleware, como el
  handler de una ruta.
- `Reply.headers()` son las cabeceras puestas hasta ahí, en minúsculas y con
  los valores de una repetida unidos por `, `, para que un middleware las lea.
- `header` pone una cabecera en lugar de los valores que tenía, sin mirar
  mayúsculas: una respuesta no lleva dos `Content-Type`. `addHeader` añade
  otro valor detrás de los que tiene, como piden `Set-Cookie`, `Vary` y
  `Link`, y `cookie` lo usa.
- Un middleware lee y cambia lo que responde `next`: `status()`, `headers()` y
  `body()`, el cuerpo cuando la respuesta lo tiene en memoria (un texto, HTML,
  JSON, bytes, una redirección o un problema) y `none` para un stream, un
  archivo, eventos o un WebSocket; `withStatus` y `withBody` dan otra con ese
  estado o ese cuerpo, con sus cabeceras. Un handler que falla con un
  `Problem` da `err` a `next`, y `Reply.problem(problem)` es la respuesta que
  el servidor daría, para añadirle cabeceras.
- `App.compress` comprime las respuestas que el cliente acepta comprimidas, con
  zstd o gzip según prefiera su `Accept-Encoding` (zstd si empatan): texto,
  JSON, JavaScript, XML y SVG de `minimum` bytes o más, y los streams de esos
  tipos mientras se envían, con `Content-Encoding` y `Vary: Accept-Encoding`.
  Una respuesta ya codificada, un archivo, los eventos y los WebSockets van
  como están. Es un middleware: comprime lo que devuelven los que se añaden
  después.
- `App.cors` deja que páginas de otros orígenes llamen a la app desde un
  navegador (CORS). `origins` son los que deja, como `https://example.com`, o
  `*` para cualquiera. Responde él mismo al preflight (un `OPTIONS` con
  `Access-Control-Request-Method`) con `204`: a un origen que deja, con
  `Access-Control-Allow-Origin`, el método pedido, `headers` o, vacío, las
  cabeceras que pidió, y `Access-Control-Max-Age` de `maxAge`; a otro, sin
  ellas, y el navegador no envía la petición. Al resto de peticiones de un
  origen que deja, también a un `Problem`, añade `Access-Control-Allow-Origin`
  y `Access-Control-Expose-Headers` con `exposed`, para que la página lea la
  respuesta. Con `credentials`, la página envía cookies: responde con el
  origen en lugar de `*` y `Access-Control-Allow-Credentials: true`. Toda
  respuesta lleva `Vary: Origin`. Es un middleware: añadido primero, rodea a
  los demás, y también lo que responden ellos, como un `401`, lleva esas
  cabeceras.
- `listen` y `start` sirven HTTP/1.1 y HTTP/2; con `tls`, sobre TLS con ALPN.
  `Server.stop` deja de aceptar conexiones y drena las abiertas: cada una
  no toma más peticiones, responde las que tiene, también las que llegaron
  antes de saberlo, y se cierra, con un GOAWAY en HTTP/2, así que su cliente
  conecta de nuevo. `stop` vuelve cuando se cerraron todas, o cuando pasa
  `grace`: las que quedan, como un stream que no termina, se cierran como
  están, y una petición que llega entonces recibe `503`. Un WebSocket cuenta
  como abierto hasta que su handler vuelve; pasada `grace`, su tarea se
  cancela. Al empezar a drenar, el `receive` de cada WebSocket abierto da los
  mensajes que ya habían llegado y después `none`; su handler aún puede enviar,
  y al volver, el servidor cierra la conexión con el código 1001. `stop` espera
  dentro de un `within` de su `grace`, así que en un `defer` lo tiene entero,
  también cuando un pánico termina el programa (11.11 del lenguaje). Con una
  señal no hay qué drenar ahí: el final del programa ya canceló los handlers, y
  para eso están `listen` y `Server.wait`. `listen` recibe
  `Interrupt` y `Terminate` (19.2): con la primera drena así, con su
  `grace`, mientras sus handlers siguen, y después termina el programa como
  la señal lo habría terminado, con `130` o `143`; una segunda lo termina en
  el acto, salvo que llegue con la primera, hasta 200 ms después de que el
  servidor la oiga, como las dos que envía `timeout`, que son una sola
  petición. `Server.wait` es esa segunda mitad de `listen`: espera a que el
  servidor pare, como cuando otra tarea llama a `stop`, y entonces vuelve y
  deja las señales como estaban; con la primera `Interrupt` o `Terminate`
  drena y termina el programa como `listen`, y si se cancela la tarea que
  espera, para el servidor. Termine como termine la espera, una señal que llegó
  mientras tanto termina el programa. Una señal que llega entre `start` y
  `wait` hace lo que hace sin ellos: cancela el programa sin drenar.
- `limits` acota lo que envía cada cliente, para que uno grande o lento no
  agote el servidor; por defecto, `ServerLimits.Default`. Un cuerpo de más de
  `maxBodyBytes` bytes es `413`, con un `Problem` que dice cómo subir el límite;
  una cabecera (la línea de la petición y sus cabeceras) de más de
  `maxHeadBytes` bytes, `431`; y
  una conexión que tarda más de `headTimeout` en enviar una cabecera o en
  terminar el handshake de TLS se cierra, también la que sigue abierta sin
  pedir nada. Un cuerpo del que no llega nada en `bodyTimeout` es `408`; un
  cliente que no toma nada de su respuesta en `replyTimeout` pierde la
  conexión, y su handler se cancela como si se hubiera ido. Los dos cuentan
  desde el último byte, no en total, así que una subida grande y lenta
  termina; `ServerLimits.Default` da 30 segundos a cada uno.
  `Request.limitBody(bytes)` cambia el límite del cuerpo para una petición,
  antes de leerlo, como hace una ruta de subidas.
- Un cliente que se va antes de su respuesta cancela la tarea que la atiende
  (11.15 del lenguaje): el handler se detiene en su siguiente espera y ejecuta
  sus `defer`, así que el trabajo de una petición abandonada no sigue.

#### 14.24.2 Handlers tipados y OpenAPI

Un handler de `get`, `post`, `put`, `patch` o `delete` con path literal puede
tomar parámetros con tipo en vez de la petición. El compilador escribe el
adaptador que los lee y convierte el resultado en una respuesta, así que la
validación es la del tipo y sus errores son `400`:

~~~tondo
app.get("/users/:id", (id: Int) { users.find(id) })                 // User?: 404 sin valor
app.get("/users", (page: Int?, search: String) { users.list(page, search) })
app.post("/users", (input: NewUser) { users.add(input) })          // el cuerpo JSON
app.delete("/users/:id", (id: Int) { users.remove(id) })           // Unit: 204
app.get("/report", report)                                         // una función con nombre
app.openApi(title: "Users", version: "1.0")                        // GET /openapi.json
~~~

- Un parámetro de tipo `http.Request` es la petición. Uno que se llama como un
  segmento `:nombre` de la ruta es ese parámetro, `String` o `Int`. Uno
  `String`, `Int`, `Float` o `Bool`, u opcional de ellos, es un parámetro de
  query: sin `?` es obligatorio; un `Bool` se escribe `true` o `false`, y otro
  texto, como un número que no lo es, es un `400` que dice cuál y por qué. Cualquier otro tipo es el cuerpo JSON (`std.json`), uno por
  handler y nunca en `GET` ni en `DELETE`; un parámetro que no encaja es un
  error de compilación que dice de dónde se puede leer.
- El resultado se convierte: una `Reply` se envía tal cual; un `String`, como
  texto; `Unit`, como `204`; `T?`, como `T` o `404` sin valor; cualquier otro,
  como JSON. Un handler `T ! http.Problem` falla con su problema, y uno
  `T ! E` con otro error lo envía como `Problem.from(error)`, un `500`. Un
  closure sin tipo esperado declara su resultado para poder fallar:
  `(): String ! StoreError { ... }`.
- Cada ruta con path literal, tipada o no, lleva su operación OpenAPI 3.1:
  parámetros, cuerpo y respuestas, con los JSON Schemas de sus tipos tal como
  `std.json` los escribe. `App.openApi` sirve el documento de todas, también
  las de las apps montadas, en `path`.

### 14.25 `std.diagnostics`

`std.diagnostics` da al programa contadores propios, que `tondo counters`
muestra junto a los del runtime (7.5 del toolchain); los de los dos, para
enviarlos a donde quiera; y la pila de la tarea que lo pide:

~~~tondo
import std.diagnostics

let served = diagnostics.counter("requests served")
served.add()
diagnostics.gauge("queue length").set(12)
for metric in diagnostics.metrics() {
    statsd.gauge("runtime.{metric.name}", metric.value)   // memory.held, tasks.live…
}
let frames = diagnostics.stack()                 // la función que llama, primero
~~~

La superficie es:

~~~tondo pseudocode
pub type Counter
pub type Gauge

pub fn counter(name: String): Counter
pub fn gauge(name: String): Gauge
pub fn Counter.add(self, amount: Int = 1)
pub fn Counter.value(self): Int
pub fn Gauge.set(self, value: Int)
pub fn Gauge.add(self, amount: Int)
pub fn Gauge.value(self): Int

pub type Metric = { name: String, value: Int, unit: String, gauge: Bool }
pub fn metrics(): Array[Metric]

pub type Frame = { function: String, file: String, line: Int, column: Int }
pub fn stack(): Array[Frame]
impl Display for Frame
~~~

- Un nombre da siempre el mismo contador, desde cualquier tarea, así que el
  programa no tiene que guardarlo ni pasarlo. Pedir con `counter` el nombre de
  un gauge, o al revés, y un nombre vacío son pánicos que dicen qué pedir.
- Un `Counter` solo crece, y `tondo counters` muestra su ritmo por segundo y
  su total; `add` con un número negativo es un pánico, porque lo que baja es
  un `Gauge`. Un `Gauge` es un nivel que sube y baja.
- Cambiar o leer un contador es una operación atómica, sin locks.
- `metrics` da cada contador que `tondo counters` muestra en ese momento: los
  del runtime, con sus nombres de grupo (`memory.held`, `tasks.live`,
  `collector.paused`…, 7.5 del toolchain), y los del programa, con
  `program.` delante. `unit` es `bytes`, `us` o vacía, y `gauge` dice si es un
  nivel o un total que solo crece. El runtime cuenta para las herramientas solo
  cuando alguna lo observa, para no costar nada a un programa que nadie mira;
  un programa que llama a `metrics` cuenta desde que empieza, porque el
  compilador lo ve.
- `stack` da los marcos de la tarea que lo llama, desde la función que llama a
  `stack` hacia fuera, sin los del runtime: con las funciones inlined, como el
  informe de un pánico. `Display` de un `Frame` es `función (archivo:línea:columna)`.

### 14.26 `std.profile`

`std.profile` deja que el programa haga perfiles de sí mismo, como los de
`tondo profile` (7.15 del toolchain): dónde gasta su tiempo de procesador, qué
asigna y retiene, y dónde están sus tareas; para guardarlos o enviarlos a un
servicio, como hace un profiler continuo. Y labels que los dividen:

~~~tondo
import std.fs
import std.profile

fn serve(request: Request): Response ! fs.FsError {
    let cpu = profile.startCpu()
    let response = profile.withLabels(["endpoint": request.path], () => handle(request))
    fs.writeBytes("cpu.pprof", cpu.stop().pprof())?
    response
}
~~~

La superficie es:

~~~tondo pseudocode
pub type Profile
pub type CpuProfile

pub fn startCpu(every: time.Duration = time.milliseconds(1)): CpuProfile
pub fn CpuProfile.stop(self): Profile
pub fn CpuProfile.period(self): Profile
pub fn startMemory(every: Int = 512 * 1024)
pub fn memory(): Profile
pub fn tasks(): Profile
pub fn startBlocking(every: time.Duration = time.microseconds(100))
pub fn blocking(): Profile
pub fn startContention(every: time.Duration = time.microseconds(100))
pub fn contention(): Profile
pub fn Profile.pprof(self): Array[Byte]
pub fn Profile.folded(self): String
pub fn Profile.since(self, earlier: Profile): Profile
pub fn withLabels[T: ~Copy](labels: Map[String, String], body: fn(): T): T

pub type Labels
pub fn setLabels(labels: Map[String, String]): Labels
pub fn Labels.restore(self)
~~~

- `startCpu` muestrea dónde están los hilos del programa cada `every` de
  procesador, de 1 ms a 1 s, hasta `stop`; solo hay uno a la vez, y otro
  `startCpu` antes de `stop` es un pánico que lo dice. Si una traza o los
  perfiles de las pruebas ya muestrean, sigue su intervalo, y el pprof dice
  cuál. Sus muestras llevan la etiqueta `thread` y los labels de la tarea que
  corría. `period` da lo muestreado desde `startCpu` o el `period` anterior
  y sigue muestreando, y `stop` lo muestreado desde el último de los dos: un
  profiler continuo llama a `period` en cada periodo.
- `startMemory` muestrea desde entonces lo que el programa asigna, una
  asignación por cada `every` bytes de media, como `TONDO_DIAGNOSTICS=1`; `memory`
  da la memoria viva y lo que asignó cada pila, como `tondo profile
  --memory`. Sin muestreo, `memory` es un pánico que dice cómo encenderlo.
- `tasks` da dónde está cada tarea, con la etiqueta `state`.
- `startBlocking` muestrea desde entonces dónde esperan las tareas a otras:
  un canal, un `select`, un `join` o un grupo, y los locks, semáforos y
  barreras de `std.sync`; no las esperas de un `sleep` ni las de E/S. Toma
  una espera por cada `every` esperado de media, y toda espera más larga.
  `blocking` da cuántas esperas y cuánto tiempo desde cada pila, como el
  block profile de Go.
- `startContention` muestrea los locks de `std.sync` que otras tareas
  esperaron, del mismo modo; `contention` da dónde los soltó quien los tenía y
  cuánto le esperaron, como el mutex profile de Go: el código que retiene un
  lock más de la cuenta. Sin muestreo, `blocking` y `contention` son pánicos
  que dicen cómo encenderlo.
- `pprof` da el perfil en el formato de pprof, comprimido con gzip, con la
  función, el archivo y la línea de cada marco, los del runtime y los de C
  por su nombre; `folded`, una línea por pila, sus marcos desde el más externo
  unidos por `;` y cuánto tomó.
- `since` da lo que pasó entre un perfil anterior y este, que deben ser del
  mismo tipo, y si no es un pánico que nombra los dos: lo que se suma desde
  que empezó el muestreo, las asignaciones de `memory` y las esperas de
  `blocking` y `contention`, menos lo que tenía `earlier`, por pila y labels;
  lo que es de ahora, como la memoria viva, tal cual; y el pprof dice el
  inicio y la duración del periodo. Es el perfil delta que envían Datadog y
  los profilers de Go cada minuto: `memory.since(last)`.
- `withLabels` ejecuta `body` con esos labels, además de los que la tarea ya
  tenía, que los del mismo nombre reemplazan; las tareas que lanza los
  heredan. Los labels son un contexto de `std.profile` (11.16 del lenguaje):
  `withLabels` lo cambia mientras corre `body`, y los campos `@label` de los
  contextos de la tarea se añaden a los suyos, como si se hubieran dado en un
  `withLabels`. Da lo que da `body`: un cuerpo que puede fallar da su resultado,
  que se propaga con `?`. Los perfiles de `std.profile`, los de `tondo
  profile` y los de `tondo test --profile` llevan los labels. El runtime
  guarda un número limitado de conjuntos de labels distintos, así que los que
  cambian en cada petición, como el de un span, no crecen sin fin: la muestra
  de un conjunto que ya se reemplazó no lleva labels.
- `setLabels` añade los labels a los de la tarea como `withLabels`, pero sin
  bloque: hasta que se restaura el `Labels` que devuelve, que son los que la
  tarea tenía. Sirve cuando empezar y terminar son llamadas distintas, como
  las de un span: `let previous = profile.setLabels(["span": id])` y
  `defer previous.restore()`. `restore` deja los labels como estaban al
  llamar a `setLabels`, y una tarea que termina sin restaurarlos no los pasa a
  ninguna otra que no haya lanzado antes.

### 14.27 `std.embed`

`std.embed` guarda en el ejecutable archivos del paquete, leídos al compilar:
páginas, plantillas, datos o un sitio entero, que el programa usa sin
buscarlos en el disco al ejecutar:

~~~tondo
import std.embed
import std.fs
import std.http

const Banner: String = embed.text("banner.txt")
const Logo: Array[Byte] = embed.bytes("static/logo.png")
const Site: fs.FileSystem = embed.files("static")

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/banner", request => http.Reply.text(Banner))
    app.files("/", Site)
    app.listen(port: 8080)?
}
~~~

La superficie es:

~~~tondo pseudocode
pub fn text(path: String): String
pub fn bytes(path: String): Array[Byte]
pub fn files(path: String): fs.FileSystem
~~~

- `text`, `bytes` y `files` se evalúan al compilar: su argumento es un
  literal de string y su resultado una constante (6.5 del lenguaje), que vale
  en una `const` y en cualquier expresión. El ejecutable lleva los bytes entre
  sus datos, sin copiarlos al arrancar ni al usarlos, y al ejecutar no lee el
  disco.
- La ruta es relativa al directorio del archivo que la escribe, con `/` en
  todos los sistemas, y no sale del paquete: del directorio de su
  `tondo.toml`, o del de un programa de un solo archivo. Un enlace en la
  ruta, o bajo el directorio que lee `files`, se sigue si es relativo y queda
  dentro del paquete; uno absoluto, aunque nombre un sitio de dentro, o uno
  que sale del paquete es `E1904`. También lo es, bajo el directorio que lee
  `files`, un enlace que lleva a un directorio en el que está.
- `text` lee un archivo UTF-8 y `bytes` cualquiera. `files` lee un directorio
  y todo lo que hay debajo, salvo los archivos y directorios cuyo nombre
  empieza por `.`.
- Un archivo que no existe, un directorio donde va un archivo o al revés, una
  ruta que sale del paquete, un archivo que no es UTF-8 en `text` y un
  argumento que no es un literal son `E1904`; el error dice qué hay en ese
  directorio y qué escribir.
- `files` da un `FileSystem` (10.5) que solo se lee, con los archivos bajo el
  directorio embebido y sus paths relativos a él; `tag` da el resumen del
  contenido de cada uno, el `ETag` con que `std.http` lo sirve.
- Los archivos embebidos son entradas del build: `tondo run`, `tondo test` y
  `--watch` compilan de nuevo cuando cambian (6 y 7.10 del toolchain).
- Un provider o un generador no embebe: lo que lee le llega como input (27.5
  del lenguaje), y `std.embed` es `E2108`.

### 14.28 `std.url`

`std.url` lee y escribe URLs y referencias relativas como las define RFC 3986:
las de un enlace, una redirección o una petición.

~~~tondo
import std.url

let page = url.parse("https://ada@example.com:8443/docs/a%20b?q=tondo&tag=x#intro")?
// page.scheme "https", page.host "example.com", page.port some(8443),
// page.path "/docs/a b", page.param("q") some("tondo")
let next = page.resolve("../img/logo.png?v=2")?   // https://ada@example.com:8443/img/logo.png?v=2
let moved = page with { path: "/v2{page.path}", query: url.encodeQuery(["q": "a b"]) }
~~~

La superficie es:

~~~tondo pseudocode
pub type Url = {
    scheme: String           // "https"; vacío en una referencia relativa
    user: String
    password: String?
    host: String             // sin corchetes en IPv6
    port: Int?
    path: String             // decodificado
    query: String            // como se escribe, sin `?`
    fragment: String         // decodificado, sin `#`
}
pub type UrlError = { message: String, offset: Int }

pub fn parse(text: String): Url ! UrlError
pub fn Url.isAbsolute(self): Bool
pub fn Url.resolve(self, reference: String): Url ! UrlError
pub fn Url.param(self, name: String): String?
pub fn Url.params(self, name: String): Array[String]
pub fn Url.escapedPath(self): String
pub fn encodeQuery(values: Map[String, String]): String
impl Display for Url
~~~

- `parse` acepta una URL absoluta o una referencia relativa (`/docs`,
  `../a.png`, `?page=2`, `#top`). Decodifica `path` y `fragment`; `Display` los
  vuelve a codificar donde hace falta, así que un `Url` cambiado con `with`
  escribe una URL válida. Al leer una referencia, `Url` distingue una
  autoridad, una query o un fragmento vacíos de su ausencia. `Display`
  conserva los delimitadores `//`, `?` y `#` de esas partes vacías incluso
  tras un cambio con `with` que las deje vacías. Sin autoridad, un esquema
  seguido de una ruta absoluta se escribe sin añadir `//`, como en `http:/x`.
  La ruta conserva cómo se escribió, si es una
  codificación válida, mientras `path` sea lo que decodifica: `/a%2Fb` da
  `path` `/a/b` y se escribe otra vez `/a%2Fb`, que `escapedPath()` da; si
  `path` cambia, se codifica el nuevo. `Url` guarda esa forma en un campo
  privado con valor por defecto, así que otro módulo lo construye con un
  literal de los demás campos y sus patrones terminan en `..`. Una URL que no
  se lee, como un puerto que no es un número, un esquema o un host con un
  carácter que no admiten, o unos corchetes que no encierran una dirección
  IPv6 (con su zona tras `%25`, RFC 6874), es `UrlError` con el offset de lo
  que falla.
- `resolve` da la URL de una referencia vista desde esta, como un navegador
  resuelve un enlace (RFC 3986, 5.2), con sus `.` y `..` quitados.
- `param` y `params` leen la query como un formulario, con `+` como espacio:
  el primer valor de un nombre, o todos. `encodeQuery` escribe una query así,
  en el orden del mapa.

### 14.29 Compresión: `std.gzip` y `std.zstd`

`std.gzip` y `std.zstd` comprimen en los formatos gzip (RFC 1952) y Zstandard
(RFC 8878), bytes enteros o streams de `std.io`:

~~~tondo
import std.gzip
import std.zstd

let packed = gzip.compress(fs.readBytes("site.json")?)
let same = gzip.decompress(packed)?
let small = zstd.compress(same)

let log = gzip.writer(fs.open("app.log.gz", fs.OpenMode.Write)?.writer())
log.writeLine("started")?
log.close()?
let dump = zstd.reader(fs.open("dump.zst", fs.OpenMode.Read)?.reader())
let text = dump.readText()?
~~~

Los dos módulos tienen la misma superficie; `std.gzip` añade el nivel:

~~~tondo pseudocode
// std.gzip
pub enum GzipError { InvalidData, TooLarge(Int) }
pub type GzipLimits = { maxOutputBytes: Int }
pub const GzipLimits.Default: GzipLimits                    // 128 MiB
pub fn compress(data: Array[Byte], level: Int = 6): Array[Byte]
pub fn decompress(data: Array[Byte], limits: GzipLimits = GzipLimits.Default): Array[Byte] ! GzipError
pub fn writer(to: io.Writer, level: Int = 6): io.Writer
pub fn reader(from: io.Reader): io.Reader

// std.zstd
pub enum ZstdError { InvalidData, TooLarge(Int) }
pub type ZstdLimits = { maxOutputBytes: Int }
pub const ZstdLimits.Default: ZstdLimits                    // 128 MiB
pub fn compress(data: Array[Byte]): Array[Byte]
pub fn decompress(data: Array[Byte], limits: ZstdLimits = ZstdLimits.Default): Array[Byte] ! ZstdError
pub fn writer(to: io.Writer): io.Writer
pub fn reader(from: io.Reader): io.Reader
~~~

- El nivel de gzip va de 0, que no comprime, a 9, el más pequeño y lento; 6 es
  el de la herramienta `gzip` y el de Go, y uno fuera de ese rango se toma como
  el extremo más cercano. Zstandard comprime como `zstd -1`, el más rápido de
  sus niveles.
- `decompress` y `reader` leen varios miembros o frames seguidos, como
  `gunzip` y `zstd -d`. Unos datos que no son del formato, que se cortan o cuyo
  checksum no cuadra dan `InvalidData` del error del módulo en `decompress`, e
  `IoError.InvalidData` en el `reader`, en la lectura que llega a ellos.
- `decompress` tiene en memoria lo que descomprime, que unos pocos kilobytes
  pueden hacer gigabytes: más de `limits.maxOutputBytes` bytes es
  `TooLarge(maxOutputBytes)`, cortado al llegar al límite. El `reader` no
  tiene límite: da los datos por partes, y quien los lee decide cuántos.
- Un `writer` comprime lo que recibe y lo escribe en `to` por bloques. `flush()`
  escribe lo comprimido hasta entonces, para quien lo lee mientras llega.
  `close()` cierra el writer: escribe el final del formato y suelta `to`, que
  se cierra con su última copia (10.3). Así,
  `gzip.writer(fs.open(path, fs.OpenMode.Write)?.writer())` cierra el archivo
  al cerrarse, y `gzip.writer(console.stdout())` deja la salida abierta.
  Abandonado, el writer se cierra solo y pierde el error de ese cierre, como
  cualquier stream.
- Un `reader` descomprime lo que lee de `from` según se le pide; cerrarlo
  suelta `from`, con la misma regla.

---

### 14.30 `std.xml`

`std.xml` escribe y lee XML 1.0 como `encoding/xml` de Go: un record es un
elemento y sus campos, sus hijos, salvo los que unas anotaciones hacen
atributos o texto. Y lee XML de forma desconocida como un árbol:

~~~tondo
import std.xml

@xml.Name("rss")
pub type Feed = {
    @xml.Attribute
    version: String
    channel: Channel
}

pub type Channel = {
    title: String
    @xml.Name("item")
    items: Array[Item]
}

pub type Item = {
    title: String
    link: String
    @xml.Attribute
    guid: String?
}

let feed = xml.decode[Feed](text)?
let written = xml.encode(feed, pretty: true)
let root = xml.parse(text)?
for channel in root.children("channel") {
    for item in channel.children("item") {
        console.println("{item.attribute("guid")}: {item.text()}")
    }
}
~~~

La superficie es:

~~~tondo pseudocode
pub annotation Name = { value: String }
pub annotation Attribute = {}
pub annotation Text = {}

pub type XmlError = { message: String, line: Int, column: Int }

pub fn encode[T: serialization.Encode](value: T, pretty: Bool = false): String
pub type XmlLimits = { maxNestingDepth: Int }
pub const XmlLimits.Default: XmlLimits                      // 128
pub fn decode[T: serialization.Decode](text: String, limits: XmlLimits = XmlLimits.Default): T ! XmlError

pub type Element = { name: String, attributes: Map[String, String], nodes: Array[Node] }
pub enum Node { Element(Element), Text(String) }
pub fn parse(text: String, limits: XmlLimits = XmlLimits.Default): Element ! XmlError
pub fn Element.child(self, name: String): Element?
pub fn Element.children(self, name: String): Array[Element]
pub fn Element.attribute(self, name: String): String?
pub fn Element.text(self): String
impl Display for Element
~~~

- Un valor es un elemento con el nombre de su tipo, o el de su `@xml.Name`;
  cada campo, un hijo con el nombre del campo, o el de su `@xml.Name`, en su
  orden. Un `Array` da un hijo por elemento, todos con ese nombre, sin
  envoltorio; un opcional sin valor no da ninguno. Un `Map` da un hijo por
  clave. Un nombre escribe como `_xHHHH_`, en hexadecimal, cada carácter que
  no puede ir en un nombre de XML, como un espacio o un dígito al principio,
  y el `_` que va antes de una `x`; una clave vacía es `_x_`. `decode` lo
  deshace, así que todo mapa vuelve igual, y los nombres válidos no cambian.
- `@xml.Attribute` hace de un campo un atributo, y `@xml.Text` el texto del
  elemento; los dos son para escalares: textos, números, `Bool`,
  `time.DateTime` y enums sin datos. Un escalar se escribe como texto, como en
  `std.json`, y se lee de su texto, como `serialization.Event.Untyped` (14.7).
  Las notas de estas anotaciones solo las lee `std.xml`: el JSON del mismo
  tipo no cambia.
- `decode` lee el elemento raíz, sea cual sea su nombre. Un elemento con
  atributos o hijos es un mapa de ellos; uno solo con texto es ese texto, que
  un record también lee como mapa, con su texto en el campo `@xml.Text`. Los
  hijos seguidos del mismo nombre son la lista de un campo `Array`, y un
  campo `Array` sin ninguno es una lista vacía, como la escribe `encode`. Ignora
  los elementos y atributos que el tipo no tiene, y falla con `XmlError`, con
  el camino del elemento (`/rss/channel/item`), su línea y su columna, ante un
  XML mal formado, un campo obligatorio que falta o un texto que no es del
  tipo. Los prefijos de los nombres, como `atom:link`, son parte del nombre;
  no se resuelven los namespaces.
- No se leen DTDs ni entidades externas: solo las cinco predefinidas y las
  numéricas, así que un documento no puede pedir archivos ni crecer sin fin.
  Los elementos anidan hasta `limits.maxNestingDepth` niveles, 128 por
  defecto, como los valores de `std.json`.
- `parse` da el árbol de un XML de forma desconocida: el elemento raíz, con
  sus atributos y sus nodos, elementos y texto, sin comentarios ni
  instrucciones de proceso. `child` da el primer hijo de ese nombre,
  `children` todos, y `text` el texto de sus nodos, unido. `Display` lo escribe
  como XML.
- `encode` escribe UTF-8 sin la declaración `<?xml ...?>`; `pretty` sangra los
  hijos con dos espacios.

### 14.31 `std.template`

`std.template` escribe texto y HTML desde plantillas: texto con acciones entre
`{{` y `}}` cuyas expresiones son de Tondo. Una plantilla cuyo texto se conoce al
compilar se compila con el programa, tipada como cualquier código; un `Set`
carga plantillas mientras el programa corre, como los temas de un generador de
sitios.

~~~text
{{ extends "base.html" }}

{{ block "content" }}
  <h1>{{ name }}</h1>
  {{ for post in posts }}
    {{ if not post.draft }}
      <h2><a href="/posts/{{ post.slug }}">{{ post.title }}</a></h2>
      <p>{{ post.views:>6 }} views · {{ post.tags.join(", ") }}</p>
      {{ with author = post.author }}<p>by {{ author.name }}</p>{{ end }}
      {{ include "card.html" post }}
    {{ end }}
  {{ else }}
    <p>No posts yet.</p>
  {{ end }}
{{ end }}
~~~

~~~tondo pseudocode
let page = template.html[Blog](embed.text("templates/blog.html"))
let html = page.render(blog)

var site = template.Set.html()
site.addFiles(fs.disk("themes/simple"), "**/*.html")?
site.functions(Helpers {})
let out = site.render("post.html", post)?
~~~

~~~tondo pseudocode
pub type Template[T]
pub fn html[T](source: String): Template[T]
pub fn text[T](source: String): Template[T]
pub fn Template[T].render(self, data: T): String
pub fn Template[T].write(self, data: T, out: io.Writer): !io.IoError

pub type Set
pub fn Set.html(): Set
pub fn Set.text(): Set
pub fn Set.add(mut self, name: String, source: String): !TemplateError
pub fn Set.addFile(mut self, path: String): !TemplateError
pub fn Set.addFiles(mut self, files: fs.FileSystem, pattern: String = "**"): !TemplateError
pub fn Set.functions[H: reflect.Reflect + Send](mut self, helpers: H)
pub fn Set.render[T: reflect.Reflect + Send](self, name: String, data: T): String ! TemplateError
pub fn Set.write[T: reflect.Reflect + Send](self, name: String, data: T, out: io.Writer): !TemplateError

pub type Html = { value: String }
pub type TemplateError = { message: String, template: String, line: Int, column: Int }
~~~

**Acciones**

- `{{ expresión }}` escribe el valor con su `Display`; `{{ expresión:formato }}`,
  con un formato de la interpolación (lenguaje 19.6).
- `{{ if c }}`, `{{ else if c }}`, `{{ else }}`, `{{ end }}`: la condición es un
  `Bool`; no hay truthiness, como en el lenguaje.
- `{{ for x in xs }} … {{ else }} … {{ end }}` recorre un array, un `Set`, un
  `Deque`, un rango o un mapa, este con `(clave, valor)` en su orden; el `else`
  se escribe cuando no da ninguna vuelta. `{{ break }}` y `{{ continue }}`.
- `{{ with x = opcional }} … {{ else }} … {{ end }}` liga el valor de un `T?`
  que lo tiene.
- `{{ let x = expresión }}`: un nombre hasta el final del bloque en que está.
  `{{ var x = expresión }}` es uno que cambia: `{{ x = expresión }}` le da
  otro valor, y `{{ x += expresión }}`, con `-=`, `*=`, `/=` o `%=`, el de la
  operación, también dentro de los bloques que lo siguen, `for` incluido.
  Solo cambia un `var` de la misma plantilla: cambiar otro nombre es un error
  al leerla, que dice que lo declare con `var`.
- `{{ block "nombre" }} … {{ end }}`: una parte con nombre y su contenido por
  defecto. `{{ extends "base.html" }}`, como primera acción, hace de la
  plantilla la de `base.html` con los bloques que ella define; fuera de ellos
  solo puede haber espacio. En un `Set`, el nombre puede llevar valores,
  `{{ extends "{section}/baseof.html" }}`, que se calculan con el dato al
  escribir; en una plantilla compilada es `E1906`.
- `{{ define "card" }} … {{ end }}`, fuera de todo bloque, escribe en el texto
  de una plantilla otra con nombre, que no se escribe donde está e
  `include` escribe por ese nombre; no ve los nombres de la plantilla que la
  define. En un `Set` es una plantilla más del conjunto, que reemplaza a una
  del mismo nombre; en una compilada, `include` busca su nombre en las
  plantillas que la plantilla que lo escribe y las que la incluyen definen,
  y si no, un archivo. Una plantilla no define dos veces un nombre.
- `{{ include "card.html" expresión }}` escribe otra plantilla con ese dato;
  sin él, con `self`. `{{ include "card.html" title: t, size: 3 }}` le da
  valores por nombre, que lee como nombres: `{{ title }}`; ve solo esos, y
  `self` es el conjunto de ellos. Un `include` lleva un dato o nombres, no
  ambos. El nombre puede calcularse, con un string con valores o un nombre:
  `{{ include "summary/{kind}.html" self }}`.
- `{{// comentario }}` no escribe nada.
- `{{-` quita el espacio en blanco de antes, y `-}}` el de después. Una línea
  que solo tiene acciones que no escriben (`if`, `else`, `end`, `for`, `with`,
  `let`, `var`, un cambio de un `var`, `block`, `define`, `extends`,
  comentarios) desaparece entera, con su salto de
  línea, así que los bloques no dejan líneas vacías. El último salto de línea
  de una plantilla no se escribe.

**Expresiones**

- Son de Tondo: literales, también de arrays (`[a, b]`), mapas
  (`["k": v]`, `[:]`) y caracteres, con un tipo para los elementos, las
  claves y los valores, como en el lenguaje; strings con valores dentro,
  `"{title} ({count:>3})"`, que se escriben como las acciones; nombres, campos (`post.title`),
  índices (`tags[0]`, `counts["a"]`), llamadas, métodos, `not`, aritmética,
  comparaciones, `in`, `and`, `or`, rangos e `if` que da un valor,
  `if oferta { "oferta" } else { "" }`, con su `else`.
- Un nombre es una variable de `let`, `var`, `for` o `with`; si no, un campo del dato
  de la plantilla, y `self` es el dato entero; si no, una función.

**Compiladas**

- `template.html` y `template.text` piden un texto que se conoce al compilar:
  un string crudo, `r"..."`, o `embed.text(...)`; otro es `E1906`, que dice que
  use un `Set`. La plantilla se traduce a código Tondo del programa: se
  comprueba entera al compilar, con los tipos de `T`, y `render` no falla. Los
  errores de sintaxis y de estructura son `E1906`; los de sus expresiones, los
  de cualquier expresión de Tondo; todos en la línea y la columna de la
  plantilla.
- Sus expresiones ven lo que ve el archivo que la compila: sus funciones, los
  módulos que importa y cualquier método, con la visibilidad de ese módulo.
- `include` con valores por nombre los da como un record propio, con un campo
  por nombre del tipo de su valor, y la plantilla incluida se compila para
  él. Un nombre que se calcula es `E1906`: una plantilla compilada lee al
  compilar las que incluye.
- `extends` e `include` leen, al compilar, otras plantillas junto a la suya:
  en la carpeta del archivo de `embed.text`, o en la del archivo de Tondo para
  un literal. Una plantilla incluida se compila para el tipo del dato que
  recibe.

**Cargadas**

- Un `Set` guarda plantillas por nombre: `add` con el que se le da, `addFile`
  con su ruta, y `addFiles` los archivos de un árbol de `std.fs` (10.5) que
  toma un patrón de `path.matches`, con su ruta en el árbol: los de un
  directorio con `fs.disk`, o los que el ejecutable lleva con `embed.files`.
  Cada una se lee
  al añadirla, y una sintaxis mal escrita es un `TemplateError`; o `E1906` al
  compilar, si su texto se conoce entonces. `extends` e `include` nombran otras
  del mismo `Set`.
- Ve los datos por reflexión (14.8), con los mismos nombres que el código: sus
  campos y métodos `pub`; y, de `String`, `Array`, `Map` y los opcionales,
  estos métodos del prelude:
  - `String`: `length`, `isEmpty`, `contains`, `startsWith`, `endsWith`,
    `find`, `replace`, `split`, `lines`, `words`, `trim`, `trimStart`,
    `trimEnd`, `toUpper`, `toLower`, `padStart`, `padEnd`, `repeat`,
    `removePrefix`, `removeSuffix`.
  - `Array`: `length`, `isEmpty`, `contains`, `first`, `last`, `get`, `take`,
    `drop`, `reversed`, `enumerate`, `join`, `concat`.
  - `Map`: `length`, `isEmpty`, `contains`, `get`, `keys`, `values`,
    `entries`.
  - Opcionales: `isSome`, `isNone`, y `value ?? fallback` (lenguaje 17.13).
- Un `json.Value`, `yaml.Value` o `toml.Value` se lee como lo que tiene: un
  texto es un `String`, un número un `Int` o un `Float`, un booleano un
  `Bool`, y un array o un mapa se recorre con `for` y se lee por sus
  índices y claves, cada parte igual; se escribe como su texto, o como su
  formato el resto. Un `url.Url` se escribe como su texto y da sus partes
  por nombre: `{{ link.host }}`.
- Una plantilla cargada no conoce los tipos del programa: `Card { ... }` es
  un `TemplateError` que dice que nombre los valores o construya el record
  en una función. Un array o un mapa de tipos mezclados también lo es.
- Los métodos `pub` de los valores que se dan con `functions` cuyos parámetros
  y resultado implementan `Reflect` son funciones (`TemplateError` lo
  implementa, para una que falla con él):
  `{{ slug(title) }}` llama a `helpers.slug(title)`, como `reflect.call`,
  con sus valores por defecto y sus argumentos variádicos. Una que da `T ! E`
  escribe su valor, y su fallo es el `TemplateError`, con el texto del error.
- Un campo, un método o una función que no existe, una condición que no es un
  `Bool`, un índice fuera de rango, una división por cero, una operación de
  enteros cuyo resultado no cabe en `Int`, un entero de los datos que no cabe
  en `Int`, comparar con `==`, `!=`, `in` o `contains` valores de un tipo que
  no es `Equatable`, o el fallo de una función es un `TemplateError` al
  escribir, con la plantilla, la línea y la columna; `write` también lo da
  cuando falla el stream.

**HTML**

- `html` y `Set.html()` escapan cada valor según dónde lo escriben, como
  `html/template` de Go: en el texto y en los atributos, `&`, `<`, `>`, `"` y
  `'`; en un atributo de URL (`href`, `src`, `action`…), además, una URL de otro
  esquema que `http`, `https`, `mailto`, `tel` o relativa se escribe
  `about:invalid`; en `<script>` y en los atributos `on…`, el valor como JSON;
  en `<style>` y `style`, solo palabras, números, colores y medidas, y si no
  `invalid`.
- Un `template.Html` se escribe tal cual en el texto: es HTML en que el programa
  confía.
- Una acción no puede escribir el nombre de un elemento o de un atributo, ni ir
  dentro de un comentario de HTML: `E1906` al compilar, `TemplateError` al
  cargar. Los comentarios de HTML de la plantilla no se escriben.
- `text` y `Set.text()` no escapan nada.

### 14.32 `std.cli`

`std.cli` lee la línea de comandos en los tipos del programa y escribe en la
terminal. Un record es un comando con sus opciones y argumentos, y un enum, un
conjunto de subcomandos; la ayuda sale de la documentación `///` de los tipos,
las variantes y los campos.

~~~tondo pseudocode
/// Builds and serves static sites.
pub enum Site {
    /// Builds the site.
    Build(Build)
    /// Serves the site and rebuilds it as files change.
    Serve { port: Int? }
    /// Prints the version.
    Version
}

pub type Build = {
    /// The site's directory.
    @cli.Argument
    source: String?
    /// Where to write the site.
    @cli.Option(short: "d", default: "public", env: ["SITE_DESTINATION"])
    destination: String
    /// Writes the drafts too.
    drafts: Bool
    /// Builds only these sections.
    section: Array[String]
}

match cli.parse[Site]() {
    Site.Build(build) => ...
    Site.Serve { port } => ...
    Site.Version => console.println("1.0")
}
~~~

~~~tondo pseudocode
pub annotation Argument = { default: String? = none }
pub annotation Option = { short: String? = none, default: String? = none, env: Array[String] = [], hidden: Bool = false }
pub annotation Rest = { name: String = "args" }
pub type CliError = { message: String, help: Bool }
pub enum Shell { Bash, Zsh, Fish }

pub fn parse[T: reflect.Reflect + Send](): T
pub fn parseArgs[T: reflect.Reflect + Send](args: Array[String]): T ! CliError
pub fn help[T: reflect.Reflect](): String
pub fn completions[T: reflect.Reflect](shell: Shell): String

pub fn isTerminal(): Bool
pub fn terminalWidth(): Int
pub type Size = { columns: Int, rows: Int }
pub fn terminalSize(): Size?
pub fn redraws(): Receiver[Size]
pub enum TerminalError { NotATerminal, Taken }
pub type Terminal
pub fn Terminal(echo: Bool = false, lines: Bool = false, screen: Bool = false, signals: Bool = true): Terminal ! TerminalError
pub fn Terminal.release(self)
pub fn Terminal.keys(self): Receiver[Key]
pub enum Key {
    Char(Char), Ctrl(Char), Alt(Char), Enter, Tab, BackTab, Backspace, Delete, Insert,
    Escape, Up, Down, Left, Right, Home, End, PageUp, PageDown, F(Int)
}
pub fn markup(text: String): String
pub enum Border { Square, Rounded, Double, Heavy, Ascii, None }
pub fn table[T: reflect.Reflect + Send](
    rows: Array[T], columns: Array[String] = [], title: String = "", border: Border = Border.Square,
): String
pub fn panel(text: String, title: String = "", border: Border = Border.Rounded, padding: Int = 1, width: Int? = none): String
pub fn rule(title: String = "", width: Int? = none): String
pub fn beside(texts: Array[String], gap: Int = 2, width: Int? = none): String
pub fn tree[T: reflect.Reflect + Send](value: T): String
pub fn bars(values: Array[(String, Float)], width: Int? = none): String
pub fn breakdown(parts: Array[(String, Float)], width: Int? = none): String
pub fn calendar(
    year: Int, month: Int, marked: Array[time.DateTime] = [],
    first: time.Weekday = time.Weekday.Monday, locale: String = "en",
): String
pub fn json[T: reflect.Reflect + serialization.Encode + Send](value: T, indent: Int = 2): String
pub fn figlet(text: String, font: String? = none, width: Int? = none): String
pub type Pane
pub fn Pane(
    text: String = "", title: String = "", size: Int? = none, ratio: Int = 1,
    border: Border = Border.None, follow: Bool = false, from: Int = 0, name: String = "",
): Pane
pub fn Pane.rows(parts: Array[Pane]): Pane
pub fn Pane.columns(parts: Array[Pane]): Pane
pub fn Pane.draw(self, size: Size): String
pub fn Pane.rooms(self, size: Size): Map[String, Size]
pub type Progress
pub fn progress(label: String, total: Int? = none): Progress
pub fn Progress.advance(self, by: Int = 1)
pub fn Progress.say(self, label: String)
pub fn Progress.finish(self, failed: Bool = false)
pub type Live
pub fn Live(): Live
pub fn Live.show(self, text: String)
pub fn Live.end(self)
pub fn ask(question: String, default: String = ""): String
pub fn confirm(question: String, default: Bool = false): Bool
pub fn choose(question: String, options: Array[String], search: Bool = false): Int
pub fn chooseMany(
    question: String, options: Array[String], chosen: Array[Int] = [], search: Bool = false,
): Array[Int]
pub fn secret(question: String): String
~~~

**Comandos**

- Cada campo de un record es una opción `--nombre`, en kebab-case (`dryRun` es
  `--dry-run`). `@cli.Option` le da una letra (`-d`), un valor por defecto
  escrito como en la línea de comandos y variables de entorno que se leen si
  falta, antes que el defecto: `env: ["DD_API_KEY", "DATADOG_API_KEY"]`, por
  orden de preferencia, la primera que existe; `hidden` la quita de la ayuda.
- `@cli.Argument` hace del campo un argumento posicional, en el orden de los
  campos: uno `T?` es opcional y va tras los obligatorios, uno `Array[T]` toma
  los que quedan y va el último.
- Un valor es un texto, un `Char`, un número, un `Bool`, un `time.Duration`
  escrito como lo lee `time.parseDuration` (`30s`, `1m30s`, `250ms`) o un enum
  sin datos (sus variantes en kebab-case), o `T?` y `Array[T]` de ellos. Un `Bool` es un
  flag: `--drafts` lo pone a `true`, y también `--drafts=false`. Un `T?` que
  falta es `none`, un `Array[T]` está vacío, uno con valor por defecto (9.2 del
  lenguaje) lo toma, que la ayuda muestra como lo escribe la línea de comandos,
  y otro sin defecto es obligatorio.
  Un `Array[T]` se repite: `--section a --section b`.
- Un enum es un conjunto de subcomandos: cada variante, en kebab-case, es uno, y
  su payload, un record o un único record entre paréntesis, da sus opciones;
  una sin payload no las tiene. Un enum dentro de otro da subcomandos anidados,
  y un argumento cuyo tipo es un enum elige un subcomando, con las opciones del
  record que lo tiene para todos.
- Las opciones de un comando valen también tras sus subcomandos: con
  `verbose` en el record de arriba, `app --verbose run` y `app run --verbose`
  son lo mismo. Una opción del subcomando con el mismo nombre o la misma letra
  la tapa. La ayuda y el autocompletado de un subcomando las muestran.
- Un campo `Array[String]` con `@cli.Rest` recibe lo que el comando no lee,
  tal como se escribió, para pasarlo a otro programa: lo que sigue a `--`, las
  opciones que no declara, con sus letras si alguna es desconocida, y los
  argumentos que sobran. El uso lo muestra como `[-- <args>...]`, con el
  nombre que da `name`. Sin él, todo eso es un error.
- Se aceptan `--nombre=valor`, `-d valor`, `-dvalor`, flags juntos (`-ab`) y
  `--` para terminar las opciones.
- `-h` y `--help` dan la ayuda del comando al que se ha llegado: su
  descripción, su uso, sus subcomandos, y sus opciones con su ayuda, su defecto
  y sus variables, `[env: DD_API_KEY, DATADOG_API_KEY]`.
- Un tipo que `std.cli` no lee es un pánico que dice los que lee.
- Las reglas de `std.validate` de los campos se comprueban al leer: una que
  se rompe es un error que nombra la opción, `` `--age` must be at least 18``
  (14.35).

**Errores**

- `parse` lee `env.args()`: con la ayuda pedida la escribe y sale con 0, y ante
  un error escribe el error y el uso del comando en stderr y sale con 2.
  `parseArgs` devuelve un `CliError`; con `help`, su `message` es la ayuda.
- Un error dice qué falta o qué sobra y propone el nombre más cercano:
  `unknown option --draft; did you mean --drafts?`.
- `completions` escribe el script de autocompletado del programa para `bash`,
  `zsh` o `fish`.

**La terminal**

- `isTerminal` dice si la salida de `console` es una terminal, y
  `terminalWidth` da su ancho, 80 si no lo es. `terminalSize` da sus columnas
  y filas, o `none` sin ella o mientras no dice su tamaño.
- `redraws` da los tamaños a los que dibujar la pantalla: uno cuando la
  terminal cambia de tamaño y otro cuando el programa vuelve tras Ctrl-Z y
  `fg`, porque las dos cosas piden dibujar de nuevo. Dos que el canal aún no
  ha dado son uno, el último. Una terminal que aún no dice su tamaño, 0 por
  0, como `script` desde una tubería o una consola serie, no da ninguno hasta
  tenerlo, y `terminalSize` es `none` mientras. Cuando la salida no es una terminal
  el canal está cerrado, así que un `for` sobre él termina enseguida, y en un
  `select` su `receive()` da `none` enseguida. Una tarea que espera en él no
  es un deadlock.
- `cli.Terminal()` toma la terminal de la entrada del programa: las teclas
  llegan según se pulsan, no en líneas, salvo con `lines: true`, y no se
  muestran, salvo con `echo: true`. `screen: true` dibuja en la pantalla
  alternativa, como los editores, y al devolverla la terminal muestra lo que
  tenía; con `signals: false`, Ctrl-C y Ctrl-Z son teclas en lugar de
  cancelar y suspender el programa. Sin terminal falla con
  `TerminalError.NotATerminal`, y mientras otro `cli.Terminal` la tiene, con
  `TerminalError.Taken`: hay uno a la vez. La devuelve como estaba su acción de
  salida (8.10 del lenguaje), también en un pánico o una cancelación, y
  `release` antes. Mientras el programa está suspendido por Ctrl-Z la
  terminal está como estaba, y `fg` la toma de nuevo y `redraws` da el tamaño
  al que dibujar. Un programa que termina con la terminal tomada la devuelve
  antes de escribir su pánico, que se lee en la pantalla principal; uno que
  nunca la toma conserva el Ctrl-Z del sistema.
- Un solo dueño lleva el modo de la terminal: una pila cuyo fondo es el modo
  con el que empezó el programa. `cli.Terminal` pone el suyo, y cada pregunta
  pone el que necesita mientras pregunta; lo que termina un nivel, un return,
  una cancelación o un pánico, deja el de debajo. Las preguntas conservan la
  pantalla alternativa y las señales que eligió el programa. Así las preguntas
  funcionan igual con un `cli.Terminal` tomado o sin él, y nada que el
  programa tenga que coordinar.
- `terminal.keys()` da las teclas pulsadas desde entonces: las flechas, Enter
  y las demás como variantes propias, una tecla con Ctrl o Alt como
  `Key.Ctrl` o `Key.Alt` con esa letra, en minúscula, y un Escape solo,
  distinguido del principio de una secuencia por la pausa que le sigue. Ctrl
  con una flecha es la flecha. Mientras una pregunta de este módulo pregunta,
  las teclas son suyas, y `keys()` no da ninguna hasta que termina; lo
  tecleado antes de que pregunte puede no llegar a ella. El canal se cierra
  cuando se devuelve la terminal o cuando esta se desconecta, en todos los
  niveles que la hayan tomado.
- `table`, `progress`, `Live` y las preguntas escriben en la salida de
  `console`, y leen de su entrada. `progress` dibuja una barra, o un spinner
  sin `total`, que `advance` avanza, `say` cambia de texto y `finish`
  termina; fuera de una terminal solo escribe una línea al terminar,
  `Building: 3/3`, con `, failed` si `failed`. `ask` da la respuesta, o el defecto si se deja vacía;
  `confirm` lee `y` o `n` y Enter; `choose` da el índice elegido;
  `chooseMany`, los índices elegidos, en orden, con los de `chosen` marcados
  al empezar: fuera de una terminal los muestra con `*` y lee los números en
  una línea, `1,3` o `1 3`, y una línea vacía o el fin de la entrada deja
  `chosen`. En una terminal, `secret` lee sin eco. Si no puede ocultar lo que
  se teclea, avisa y devuelve un texto vacío sin leer nada. Fuera de una
  terminal las preguntas se escriben igual y leen una línea, así que un
  script puede contestarlas. Cada una, según dónde corre:

| | sin terminal (una tubería, CI) | con una, sin tomar | con un `cli.Terminal` tomado | al cambiar el tamaño |
|---|---|---|---|---|
| `ask` | lee una línea | igual | líneas y eco mientras pregunta, y luego el modo del programa | nada que redibujar |
| `confirm` | `y` o `n` y Enter | igual | igual, en líneas mientras pregunta | — |
| `secret` | lee una línea | sin eco, devuelto también si se cancela o se suspende | igual | — |
| `choose` | numera las opciones y lee un número y Enter | las flechas mueven una marca y Enter elige | igual | redibuja su lista |
| `chooseMany` | numera las opciones y lee sus números en una línea | las flechas mueven una marca, Espacio marca o desmarca y Enter termina | igual | redibuja su lista |
| `progress` | una línea al terminar | en la región viva, al ancho de ahora; un spinner gira solo | igual | la región se redibuja |
| `Live` | su último texto, al terminar | en la región viva | igual | la región se redibuja, cada línea cortada al ancho |
| `table` | texto | texto del ancho de sus celdas | igual | nada: es texto ya escrito |
| `panel`, `rule`, `beside`, `tree`, `bars`, `breakdown`, `calendar`, `json`, `figlet` | texto de 80 columnas, sin colores | texto del ancho de la terminal | igual | nada: es texto ya escrito |
| `Pane.draw` | texto del tamaño que se le da | igual | igual | el programa dibuja de nuevo al tamaño nuevo |
| `markup` | texto | texto | texto | — |

  `choose` y `chooseMany` usan las flechas cuando su entrada y su salida son
  una terminal. Con `search: true`, lo que se teclea deja las opciones que
  tienen sus letras en orden, sin mirar mayúsculas, como `fzf`: las flechas
  se mueven entre ellas, Retroceso borra una letra, y en `chooseMany` Tab
  marca, porque Espacio se teclea. Fuera de una terminal `search` no cambia
  nada.
- `markup` devuelve un texto con estilos, que no escribe por sí misma:
  `[estilo]texto[/]` aplica el estilo a ese bloque y vuelve al de antes, y los
  bloques se anidan. Un estilo combina un
  color (`red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white`, `black`,
  `gray`, o `#rrggbb`), `on` y un color de fondo, y `bold`, `dim`, `italic`,
  `underline` o `strikethrough`; `[[` y `]]` escriben corchetes. Con un string
  interpolado, los valores se escriben como texto, sin leer en ellos estilos, y
  un estilo que no existe en el literal es `E1907`. Los códigos se escriben
  solo cuando la salida es una terminal y `NO_COLOR` no está definida, o con
  `FORCE_COLOR`.
- `table` devuelve una tabla con borde. Con filas que son arrays, cada una es una
  fila tal cual, `columns` son las cabeceras y sin él no hay línea de cabeceras;
  la tabla es tan ancha como la fila más ancha, las filas cortas dejan vacío lo
  que falta, y una columna va a la derecha si todo lo que tiene son números,
  escritos como texto o no. Con registros, una columna por campo, o las que
  nombra `columns` en su orden; la cabecera es el nombre del campo, y los números
  van a la derecha. Una celda puede llevar estilos de `markup` y tener varias
  líneas, que hacen su fila tan alta. `title` va centrado encima, y `border`
  elige sus líneas, `Square` si no.
- Todo lo que dibuja `std.cli` es un texto que el programa escribe: `markup`,
  `table`, `panel`, `rule`, `beside`, `tree`, `bars` y `breakdown`. Cada uno
  toma texto de varias líneas donde toma texto, así que se anidan sin un tipo
  más: una tabla dentro de un panel, dos paneles uno al lado de otro, un árbol
  en una celda. Los anchos cuentan las columnas que ocupa cada carácter en la
  terminal, dos uno que la escritura de Asia oriental hace ancho, como `漢` o
  casi todos los emoji, y ninguna una marca que va sobre el carácter anterior
  o un carácter de formato, y no cuentan los códigos de los estilos. Lo que
  llena el ancho toma `terminalWidth()`, o `width` columnas, y una línea que
  no cabe se corta con `…`. Fuera de una terminal o con `NO_COLOR` no hay
  códigos, como en `markup`. Lo `@secret`, un campo o un valor de un tipo
  secreto, se muestra `<secret>`, como en los volcados, también en `table`.
- `Border` elige las líneas de una caja o una tabla: `Square`, `Rounded`,
  `Double`, `Heavy`, `Ascii` o `None`, que en una tabla es una rejilla: sus
  columnas alineadas a dos espacios, sin líneas.
- `panel` pone el texto en una caja con un título en su borde de arriba, tan
  ancha como el texto y su `padding`, o de `width` columnas. `rule` es una
  línea de lado a lado con un título en medio. `beside` pone textos uno al
  lado de otro, a `gap` columnas, tantos por fila como caben, y los demás en
  las filas de abajo; cada uno es tan ancho como su línea más ancha y sus
  líneas empiezan a la vez.
- `tree` muestra cualquier valor como un árbol, como lo muestra el depurador:
  los campos de un record, los elementos de un array, las entradas de un mapa
  y los datos de una variante son ramas, y lo que no tiene partes acaba una,
  un texto entre comillas.
- `bars` da una barra por valor, larga según su parte del mayor, con su
  etiqueta a la izquierda y su valor a la derecha. `breakdown` da una barra
  partida según la parte de cada valor en el total y, debajo, el nombre y el
  porcentaje de cada parte; en una terminal cada parte tiene un color, y fuera
  de ella un sombreado.
- `calendar` dibuja un mes como `cal`: su nombre y año, los nombres de los
  días de la semana del `locale` desde `first`, y los días debajo. En una
  terminal hoy va subrayado y los días de `marked` en vídeo inverso; fuera de
  ella los de `marked` van entre corchetes, para que la salida de un script
  aún los muestre.
- `json` da un valor como JSON, como lo escribe `json.encode`, con cada nivel
  `indent` espacios más adentro, o en una línea con `indent: 0`; en una
  terminal sus claves, textos, números y `true`, `false` y `null` llevan
  colores propios. Lo `@secret` es `"<secret>"`, como en los volcados.
- `figlet` escribe el texto en letras grandes, como FIGlet: con su fuente
  estándar, que trae dentro (FIGlet y sus fuentes son de licencia BSD), o con
  `font`, el texto de un fichero `.flf`, como lo da `std.embed`. Las letras se
  juntan como dice la fuente. Más ancho que la terminal, o que `width`
  columnas, sigue debajo, entre palabras. Una fuente que no es de FIGlet es un
  pánico que lo dice.
- Un `Pane` es una parte de una pantalla: un texto, con un título y un borde
  si se piden, que toma un `size` fijo de filas o columnas, o una parte
  `ratio` de lo que dejan los fijos. `Pane.rows` apila paneles de arriba
  abajo y `Pane.columns` de izquierda a derecha, y se anidan. `draw(size)` da
  exactamente `size.rows` líneas de `size.columns` columnas: el texto de cada
  panel cortado a su sitio, o rellenado, así que la pantalla nunca se rompe.
  Un texto más largo que su panel se muestra desde la línea `from`, o sus
  últimas líneas con `follow`, como `tail -f`, y su borde marca en qué parte
  del texto está. `rooms(size)` da el sitio de cada panel con `name`, dentro
  de su borde, para avanzar una página de su alto. Un programa a pantalla
  completa es `cli.Terminal(screen: true)`, un `Live` y su bucle sobre
  `keys()` y `redraws()`, que a cada tamaño nuevo llama a
  `live.show(screen.draw(size))`. Sin terminal, `draw` a un tamaño que da el
  programa es texto como cualquier otro, y así lo comprueba una prueba.
- Lo que se mueve es una región viva: líneas al final de lo que escribe el
  programa, que se redibujan en su sitio. Mientras una está viva, lo que
  escriben la salida y el error de `console` va encima y la región sigue
  debajo, en una sola escritura a la terminal, así que nada parpadea;
  mientras una pregunta pregunta, la región le deja sitio, y vuelve tras la
  respuesta. Sus partes,
  dos `progress` o uno y un `Live`, van una debajo de otra. Al cambiar el
  tamaño de la terminal se redibuja, cada línea cortada a su ancho. Fuera de
  una terminal no escribe nada hasta que una parte termina, y entonces su
  último texto, una vez.
- `progress` es una parte de la región: una barra, o sin `total` un spinner
  que gira solo. `finish` deja escrita su última línea, la barra llena o `✓`
  y su texto, y `✗` cuando `failed`.
- `Live` muestra cualquier texto, de `show` en `show`. Como `cli.Terminal`,
  es un valor con acción de salida (8.10 del lenguaje): cuando termina,
  también por un pánico o una cancelación, o con `end`, su último texto queda
  escrito y el cursor debajo. El runtime hace lo mismo con toda la región
  cuando el programa termina o entra en pánico, así que un programa que falla
  a mitad de un progreso no deja la pantalla a medio dibujar.

### 14.33 `std.mcp`

`std.mcp` sirve el Model Context Protocol desde los métodos de un valor: cada
método `pub` es una herramienta, y uno con `@mcp.Resource` o `@mcp.Prompt`, un
recurso o un prompt.

~~~tondo pseudocode
/// Looks up the weather.
pub type Weather = { client: http.Client }

pub type ForecastInput = {
    /// The city, as `Madrid`.
    city: String
    /// How many days, from 1 to 7.
    days: Int?
}

/// The forecast of a city for the next days.
pub fn Weather.forecast(self, input: ForecastInput): Forecast ! WeatherError { ... }

/// How to use the service.
@mcp.Resource(uri: "weather://guide", mime: "text/markdown")
pub fn Weather.guide(self): String { ... }

mcp.serve(Weather { client: http.Client() })?
~~~

~~~tondo pseudocode
pub annotation Resource = { uri: String, mime: String = "text/plain" }
pub annotation Prompt = {}
pub type McpError = { message: String }

pub fn serve[T: reflect.Reflect + Send](server: T, name: String = "", version: String = "0.1.0"): !McpError
pub fn handler[T: reflect.Reflect + Send](server: T, name: String = "", version: String = "0.1.0"): fn(http.Request): http.Reply ! http.Problem
~~~

- Una herramienta se llama como su método, y su `///` es su descripción. Si el
  método recibe un solo record, sus campos son los argumentos de la
  herramienta, con su `///` como descripción; si no, lo son sus parámetros. Un
  argumento `T?` es opcional, y también un campo con valor por defecto (9.2 del
  lenguaje), que lo toma cuando falta. Un campo o una variante con `@name` se
  llama así en los esquemas, los argumentos y los resultados, como en
  `std.json`. El esquema JSON sale de los tipos: textos,
  `Bool`, enteros, floats, `Array[T]`, `Map[String, V]`, records como objetos y
  enums sin datos como `enum` de textos. Unos argumentos que rompen las reglas
  de `std.validate` de sus tipos dan un resultado de error que las dice, para
  que el modelo corrija su llamada (14.35).
- El resultado: un `String` es texto, `Unit` no da contenido, y otro valor se
  da como JSON en el texto y en `structuredContent`, con su `outputSchema`. Un
  `T ! E` que falla da `isError` con el `Display` del error, y un pánico,
  `isError` con su mensaje; el servidor sigue.
- Un método `pub` con `self` o `mut self` cuyos parámetros la reflexión no
  construye, o cuyo resultado no muestra, no puede ser una herramienta: es el
  error `E1912`, en el método, cuando el programa sirve su tipo, en vez de una
  herramienta que falta. El valor que se sirve puede tener partes que no
  implementan `Reflect`, como un `fs.FileSystem`, que se llevan tal cual.
- Un recurso no tiene parámetros y devuelve un `String` o bytes; si su URI
  nombra entre llaves parámetros `String`, como `r"docs://{name}"`, es una
  plantilla de recursos. Un prompt toma parámetros `String` o `String?`, sus
  argumentos, y devuelve un `String`, el mensaje del usuario.
- `serve` habla JSON-RPC por stdin y stdout, un mensaje por línea, hasta que
  stdin se cierra; mientras sirve, la salida de `console` va a stderr, porque
  stdout es el protocolo. Atiende cada petición en una tarea propia. `name` es
  por defecto el del ejecutable, y las instrucciones del servidor son el `///`
  del tipo.
- `handler` atiende el mismo protocolo en una ruta de `std.http`, un mensaje
  por `POST`, sin sesiones.
- Habla las versiones del protocolo que `tondo mcp` (toolchain 7.9).

### 14.34 `std.crypto`

`std.crypto` compara secretos, guarda contraseñas, deriva claves, sella
datos y firma, con las primitivas de ring; los PEM, el DER y los
certificados X.509 se leen y escriben en Tondo. Ninguna operación pide un
nonce, un IV o un modo: cada una hace lo seguro por sí misma.

~~~tondo pseudocode
pub type CryptoError = { message: String }

pub fn equalSecrets(a: Array[Byte], b: Array[Byte]): Bool
pub fn hashPassword(password: String): String
pub fn verifyPassword(password: String, hash: String): Bool
pub fn hkdf(secret: Array[Byte], salt: Array[Byte] = [], info: Array[Byte] = [], length: Int = 32): Array[Byte]
pub fn pbkdf2(password: Array[Byte], salt: Array[Byte], iterations: Int, length: Int = 32): Array[Byte]

pub enum Cipher { Aes256Gcm, ChaCha20Poly1305 }
pub type SecretKey
pub fn SecretKey.generate(cipher: Cipher = Cipher.Aes256Gcm): SecretKey
pub fn SecretKey.fromBytes(bytes: Array[Byte], cipher: Cipher = Cipher.Aes256Gcm): SecretKey ! CryptoError
pub fn SecretKey.bytes(self): Array[Byte]
pub fn SecretKey.seal(self, data: Array[Byte], context: Array[Byte] = []): Array[Byte]
pub fn SecretKey.open(self, sealed: Array[Byte], context: Array[Byte] = []): Array[Byte] ! CryptoError

pub enum Curve { Ed25519, P256, P384 }
pub enum KeyKind { Ed25519, EcdsaP256, EcdsaP384, Rsa }
pub type PrivateKey
pub type PublicKey
pub fn PrivateKey.generate(curve: Curve = Curve.Ed25519): PrivateKey
pub fn PrivateKey.fromPem(text: String): PrivateKey ! CryptoError
pub fn PrivateKey.pem(self): String
pub fn PrivateKey.kind(self): KeyKind
pub fn PrivateKey.publicKey(self): PublicKey
pub fn PrivateKey.sign(self, data: Array[Byte]): Array[Byte]
pub fn PublicKey.fromPem(text: String): PublicKey ! CryptoError
pub fn PublicKey.pem(self): String
pub fn PublicKey.kind(self): KeyKind
pub fn PublicKey.verify(self, data: Array[Byte], signature: Array[Byte]): Bool

pub type Certificate = {
    subject: String
    issuer: String
    names: Array[String]
    serialNumber: String
    validFrom: time.DateTime
    validUntil: time.DateTime
    der: Array[Byte]
}
pub fn certificates(pem: String): Array[Certificate] ! CryptoError
pub fn Certificate.fromDer(der: Array[Byte]): Certificate ! CryptoError
~~~

- `equalSecrets` tarda un tiempo que solo depende de las longitudes, y no
  dice con él dónde difieren dos secretos. `==` entre dos `Array[Byte]`, y
  por tanto entre dos `hash.Digest`, tarda lo mismo: comparar un HMAC con
  `==` es seguro.
- `hashPassword` hace un hash para guardar con Argon2id, los parámetros de
  OWASP y una sal propia, en el formato PHC (`$argon2id$v=19$...`).
  `verifyPassword` lee esos, los de Argon2 de otros programas, los de bcrypt
  (`$2b$...`) y los de PBKDF2 con SHA-256 como los escriben PHC, passlib
  (`$pbkdf2-sha256$...`) y Django (`pbkdf2_sha256$...`), para que los
  usuarios de otro programa conserven sus contraseñas.
- `hkdf` es HKDF con SHA-256 (RFC 5869), hasta 8160 bytes; `pbkdf2`, PBKDF2
  con HMAC-SHA-256.
- Una `SecretKey` de 32 bytes sella datos con AES-256-GCM o
  ChaCha20-Poly1305: `seal` pone delante un nonce aleatorio de 12 bytes y
  detrás la etiqueta de 16; `open` comprueba que nada cambió. `context`, como
  el identificador al que pertenecen los datos, no se cifra pero tiene que
  ser el mismo para abrirlos. Una clave no tiene `Display`: no se escribe por
  descuido en un log.
- Las claves privadas firman con Ed25519, con ECDSA sobre P-256 y SHA-256 o
  sobre P-384 y SHA-384, o con RSA, PKCS #1 v1.5 y SHA-256. `generate` hace
  claves de las curvas; las de RSA se leen de PEM. `fromPem` lee PKCS #8
  (`PRIVATE KEY`) y también `RSA PRIVATE KEY` y `EC PRIVATE KEY`, como los
  escribe OpenSSL; una clave cifrada es un error que dice cómo descifrarla.
  `pem` las escribe como PKCS #8.
- Una firma ECDSA son sus dos números seguidos, de 64 o 96 bytes, como en JWT
  y WebCrypto. `PublicKey.fromPem` lee `PUBLIC KEY`, `RSA PUBLIC KEY` y la
  clave de un `CERTIFICATE`; `pem` la escribe como `PUBLIC KEY`.
- `certificates` lee los certificados de un texto PEM en su orden, como se
  escribe una cadena: el sujeto y el emisor como los escribe RFC 4514
  (`CN=example.com,O=Acme`), los nombres DNS y las direcciones IP de su
  extensión de nombres alternativos, el número de serie en hexadecimal, sus
  fechas de validez y su DER. `Certificate.fromDer` lee uno de DER. La fecha de
  un certificado cuyos campos no caben en el calendario no se lee: es el mismo
  `CryptoError` que el de una fecha incompleta.

### 14.35 `std.validate`

Las reglas de un valor se escriben en su tipo, como anotaciones de sus
campos, y ningún valor leído de fuera las rompe: el `Decode` derivado las
comprueba al leer, sea de JSON, YAML, TOML, MessagePack, CBOR, XML, un
formulario, la línea de comandos o los argumentos de una herramienta MCP.
Lo obligatorio lo dice el tipo, `T` o `T?`, y un conjunto cerrado de valores
es un enum: no hay `required` ni `oneOf`.

~~~tondo pseudocode
pub type Signup = {
    @validate.Length(min: 3, max: 20)
    name: String
    @validate.Email
    email: String
    @validate.Min(18)
    @validate.Max(130)
    age: Int
    @validate.Matches(r"[a-z0-9-]+")
    slug: String?
}
~~~

~~~tondo pseudocode
pub annotation Length = { min: Int = 0, max: Int? = none }
pub annotation Min = { value: Float }
pub annotation Max = { value: Float }
pub annotation Matches = { pattern: String }
pub annotation Email = {}
pub alias Violation = serialization.Violation      // { path: String, message: String }
pub type Invalid = { violations: Array[Violation] }
pub trait Rules { fn violations(self): Array[Violation] }
pub fn check[T: reflect.Reflect + Send](value: T): !Invalid
pub fn checkAs(value: reflect.Value, info: reflect.TypeInfo): !Invalid
~~~

- `Length` cuenta los caracteres de un `String` y los elementos de un
  `Array`, `Map` o `Set`. `Min` y `Max` acotan un número; sus límites se
  escriben en el tipo del campo, `Min(18)` en un `Int` y `Max(0.5)` en un
  `Float`. `Matches` exige que todo el texto cumpla el patrón de `std.regex`;
  `Email`, que sea una dirección como las que acepta un formulario de HTML.
  En un campo opcional, la regla vale cuando hay valor.
- El compilador rechaza una regla en un tipo al que no se aplica, un `min`
  mayor que su `max`, un límite con decimales en un entero y un patrón que no
  compila (`E1908`).
- El `Decode` derivado lee el valor y, si rompe reglas, falla con
  `ErrorKind.Invalid` y una `Violation` por cada una, con el camino del campo
  y lo que pide: `age: must be at least 18`. `check` comprueba un valor hecho
  en el programa, y también los de sus campos; `checkAs`, un valor de
  reflexión como del tipo que describe `info`, para el código que lee valores
  por reflexión antes de hacerlos, como `std.mcp`. En una tupla, el camino
  lleva el índice de la parte, `t[0].x`; dentro de una unión o de una
  variante, sigue desde el valor. De un mapa comprueba también las claves, con
  el camino de su entrada: `byId[Id("long")]`.
- Un record, un enum o un newtype que implementa `Rules` tiene reglas propias,
  las que las anotaciones de sus campos no dicen: entre campos, sobre cada
  elemento de una lista o cualquier otra. `violations` da las que rompe, con
  caminos desde el valor (`"end"`, `"tags[1]"`). El `Decode` derivado las
  comprueba después de las de sus campos, junto con ellas, y `check` y
  `checkAs` también, bajo el camino del valor; la reflexión las lleva
  (`Value.brokenRules()`), sin que el programa haga nada más. Un tipo que
  implementa `Rules` y su propio `Reflect` da en él `reflectRules`; si falta,
  `E1908`.
- `Request.json[T]()` responde `422` con cada violación en `errors`, como
  extensión de RFC 9457; `cli.parse` termina con 2 y las dice; una
  herramienta de `std.mcp` devuelve el error al modelo, que corrige su
  llamada.

### 14.36 `std.archive`

`std.archive` lee y escribe zip, tar, tar.gz y tar.zst con una sola API, en
Tondo; el runtime comprime, descomprime y comprueba el CRC-32:

~~~tondo
import std.archive
import std.fs

archive.create("site.zip", fs.disk("public"))?
let read = archive.open("release.tar.gz")?
for entry in read.entries() {
    console.println("{entry.name} {entry.size}")
}
read.extract("release")?
~~~

~~~tondo pseudocode
pub enum Format { Zip, Tar, TarGzip, TarZstd }
pub enum EntryKind { File, Directory, Symlink }
pub type Entry = { name: String, kind: EntryKind, size: Int, modified: time.DateTime,
    permissions: Int, target: String? }
pub type ArchiveError = { message: String }
pub type Archive
pub type ArchiveLimits = { maxInflatedBytes: Int }
pub const ArchiveLimits.Default: ArchiveLimits              // 1 GiB
pub fn open(path: String, limits: ArchiveLimits = ArchiveLimits.Default): Archive ! ArchiveError
pub fn read(bytes: Array[Byte], limits: ArchiveLimits = ArchiveLimits.Default): Archive ! ArchiveError
pub fn Archive.format(self): Format
pub fn Archive.entries(self): Array[Entry]
pub fn Archive.readBytes(self, name: String): Array[Byte] ! ArchiveError
pub fn Archive.readText(self, name: String): String ! ArchiveError
pub fn Archive.extract(self, into: String): Unit ! ArchiveError
pub fn Archive.files(self): fs.FileSystem
pub fn create(path: String, from: fs.FileSystem, format: Format? = none): Unit ! ArchiveError
pub type Writer
pub fn writer(out: io.Writer, format: Format): Writer
pub fn Writer.add(self, name: String, data: Array[Byte], permissions: Int = 0o644): Unit ! ArchiveError
pub fn Writer.addFile(self, name: String, path: String): Unit ! ArchiveError
pub fn Writer.addDirectory(self, name: String): Unit ! ArchiveError
pub fn Writer.finish(self): Unit ! ArchiveError
~~~

- `open` y `read` reconocen el formato por sus primeros bytes, y `create` por
  la extensión del nombre (`.zip`, `.tar`, `.tar.gz` o `.tgz`, `.tar.zst` o
  `.tzst`) salvo que `format` diga otro.
- Un archivo se lee entero, y tiene lo que infla: lo que una lectura infla en
  total, un tar comprimido entero o las entradas deflactadas de un zip juntas,
  no pasa de `limits.maxInflatedBytes`; más es un `ArchiveError` que lo dice
  (7.4.1), cortado al llegar al límite.
- Un zip guarda cada archivo deflactado, o tal cual si así ocupa menos, con su
  hora en UTC y sus permisos de Unix; se leen también los de ZIP64 y los
  métodos guardado y deflate, comprobando el CRC-32. Un tar es POSIX ustar,
  con PAX para los nombres de más de 100 bytes, y se leen también los nombres
  largos de GNU; cada cabecera se comprueba con su suma. Un número del archivo
  que no cabe en `Int`, un tamaño negativo o mayor que los bytes que quedan, o
  un desplazamiento fuera del archivo es un `ArchiveError`, nunca un pánico ni
  una lectura que no acaba.
- `extract` escribe las entradas bajo `into` con sus permisos, sin los bits
  setuid, setgid y sticky; los de una carpeta, después de lo que guarda; y sus
  enlaces al final. De dos entradas con el mismo path vale la última. Se
  detiene ante una entrada cuyo path saldría de `into` o que se escribiría a
  través de un enlace, del archivo o de los que ya hay en `into`, y ante un
  enlace cuyo destino saldría de `into`, no existe o vuelve sobre sí mismo. Un
  enlace que estaba donde va un archivo se reemplaza, sin escribir en lo que
  nombra. Los dispositivos y los FIFO de un tar no se leen, y una entrada de
  un zip marcada como uno de ellos da un archivo normal.
- Un enlace duro de un tar a un archivo que va antes en él es una entrada
  `File`, con el contenido y el tamaño de ese archivo y, en `target`, el
  nombre que el tar da. `extract` escribe el contenido una vez y hace de los
  demás nombres enlaces duros a él, siempre bajo `into` y sin pasar por un
  enlace; comparten así contenido y permisos. Un enlace duro a otra cosa no
  está en `entries`, y detiene `extract` antes de escribir nada.
- `files` da las entradas como un árbol en memoria de `std.fs` (10.5). De dos
  entradas con el mismo path, lo escriba cada una como lo escriba (`a`,
  `./a`), `readBytes`, `readText` y `files` dan la última, la que `extract`
  escribe, en un tar y en un zip; si es una carpeta o un enlace simbólico, ahí
  no hay archivo.
- Un `Writer` escribe un archivo entrada a entrada en un stream, comprimido si
  el formato lo es; `finish` lo termina: el directorio central de un zip, o
  los dos bloques vacíos de un tar.
### 14.37 `std.sql`

`std.sql` habla con bases de datos SQL con una sola API. Una consulta es un
literal de string escrito donde se espera un `sql.Query`: cada valor que
interpola es un parámetro, nunca texto, así que no se puede inyectar. Las
filas se leen en los tipos del programa.

~~~tondo
import std.sql

pub type User = { id: Int, name: String, email: String? }

fn main(): !sql.SqlError {
    var db = sql.open("postgres://app:secret@db.example.com/app")?
    db.use((statement, next) {
        let outcome = next(statement)
        outcome?
    })
    let ids = [1, 2, 3]
    let users = db.query[User]("SELECT * FROM users WHERE id IN {ids}")?
    db.transaction((tx): Unit ! sql.SqlError {
        _ = tx.execute("UPDATE users SET name = {"Ada"} WHERE id = {1}")?
    })?
}
~~~

~~~tondo pseudocode
pub enum ErrorKind { Connection, NoRows, Unique, ForeignKey, NotNull, Check,
    Conflict, Syntax, Timeout, Decode, Other }
pub type SqlError = { kind: ErrorKind, message: String, code: String?, constraint: String? }
pub fn SqlError.of(kind: ErrorKind, message: String): SqlError
pub enum Value { Null, Bool(Bool), Int(Int), Float(Float), Number(String), Text(String),
    Bytes(Array[Byte]), DateTime(time.DateTime), List(Array[Value]) }
pub type Query
pub fn raw(text: String): Query
pub fn identifier(name: String): Query
pub fn join(parts: Array[Query], separator: String = ", "): Query
pub fn array[T: serialization.Encode](values: Array[T]): Query

pub enum Operation { Query, QueryOne, Rows, Execute, Begin, Commit, Rollback }
pub type Statement = { text: String, parameters: Array[Value], operation: Operation,
    system: String, database: String, host: String? }
pub type Outcome = { columns: Array[String], rows: Array[Array[Value]], affected: Int, lastId: Int? }
pub type Done = { affected: Int, lastId: Int? }
pub type Connection = { run: fn(Statement): Outcome ! SqlError, close: fn(),
    rows: (fn(Statement): Cursor ! SqlError)? = none }
pub type Cursor = { columns: Array[String], next: fn(): Array[Array[Value]] ! SqlError,
    close: fn(): Unit ! SqlError }
pub type Driver = { system: String, placeholder: fn(Int): String,
    identifier: fn(String): String, connect: fn(String): Connection ! SqlError,
    place: fn(String): (String, String?) }

pub type Database
pub fn open(url: String, connections: Int = 10, driver: Driver? = none): Database ! SqlError
pub fn Database.use(mut self,
    middleware: fn(Statement, fn(Statement): Outcome ! SqlError): Outcome ! SqlError)
pub fn Database.execute(self, query: Query): Done ! SqlError
pub fn Database.query[T: serialization.Decode](self, query: Query): Array[T] ! SqlError
pub fn Database.queryOne[T: serialization.Decode](self, query: Query): T ! SqlError
pub fn Database.rows[T: serialization.Decode](self, query: Query): Rows[T] ! SqlError
pub type Rows[T]                          // Iterator[T ! SqlError]
pub fn Rows[T].close(self): Unit ! SqlError
pub fn Database.transaction[T: ~Copy](self, work: fn(Database): T ! SqlError): T ! SqlError
pub fn Database.migrate(self, files: fs.FileSystem): Unit ! SqlError
pub fn Database.close(self)
~~~

Consultas:

- Un literal de string, con interpolaciones o sin ellas, donde se espera un
  `sql.Query` se compila como consulta: su texto es SQL; un valor de tipo
  `Query` que interpola se inserta como SQL; un `Array[Byte]` es un parámetro
  de bytes; un array es la lista `(p1, p2, …)` de sus elementos, para `IN`, y
  `(NULL)` si está vacío; cualquier otro valor es un parámetro, que debe
  implementar `serialization.Encode` y codificarse como un escalar o una
  lista de escalares (`E1105` si no). Un formato en una interpolación
  (`{x:.2}`) es `E1118`: un parámetro no tiene formato.
- Un `String` donde se espera un `Query` es `E1102`, cuyo mensaje dice que se
  escriba el literal ahí, se guarde como `let q: sql.Query = "..."`, o se use
  `sql.raw(text)` para SQL hecho en ejecución, que no tiene parámetros y
  cuyo texto decide quien lo hizo.
- `identifier` cita un nombre como lo cita la base de datos (`"x"`, o
  `` `x` `` en MySQL). `join` une consultas con un separador. `array` pasa un
  array como un solo parámetro, para las bases de datos con arrays:
  `= ANY({sql.array(ids)})` en PostgreSQL; en MySQL y SQLite es un error.
- El driver escribe los parámetros con sus marcas (`$1` en PostgreSQL, `?` en
  SQLite y MySQL), en el orden en que aparecen.

Filas:

- `query[T]` lee cada fila en un `T`; `queryOne[T]` la primera: sin filas da
  `none` si `T` es opcional, y `ErrorKind.NoRows` si no. El middleware y el
  driver reciben `Operation.QueryOne`. El driver conserva solo la primera
  fila, lee las demás hasta el final sin acumularlas y devuelve también un
  error que llegue después de la primera. No añade `LIMIT` al SQL. Si se
  cancela la lectura o no puede terminarla, descarta la conexión.
  Un record lee sus campos de las columnas del mismo nombre sin distinguir
  mayúsculas ni `_`
  (`created_at` es `createdAt`), ignora las demás, y aplica las reglas de
  `std.validate` como cualquier lectura; una fila de una columna se lee como
  ese valor, y un record o una lista de una columna de texto, como su JSON.
- `rows[T]` da las filas de una en una, cada una leída en un `T` como en
  `query`, mientras la consulta sigue abierta: se recorre con `for`, y el
  programa recibe filas sin esperar al resultado entero ni guardarlo. Cuando
  llegan deprisa se piden varias a la vez, así que, si después tardan, alguna
  puede esperar a la siguiente. Una sentencia que escribe, como `INSERT ...
  RETURNING`, se ejecuta entera antes de dar la primera. Un error anterior a
  la primera fila es el de `rows`; uno posterior, también el de una fila que
  no es un `T`, es el último elemento.
- `Rows` ocupa una conexión hasta que el programa llega al final o suelta el
  valor, como hace un `for` del que se sale con `break` o `return`. Soltarlo
  cierra la consulta antes de que el programa siga, y el error de ese cierre
  solo lo da `Rows.close`. Mientras tanto, otra sentencia del mismo `Database`
  usa otra conexión; si el pool tiene una sola, espera a que quede libre, y
  dentro del propio bucle esa espera no termina.
- Las columnas se leen como texto sin tipo, que cada escalar lee: un entero
  de SQLite es también un `Bool`; un `NUMERIC` o `DECIMAL` es un
  `math.Decimal` exacto; los arrays de PostgreSQL son listas; los bytes leen
  un `Array[Byte]`; las fechas con hora, un `time.DateTime` en UTC, y las
  fechas sin hora, texto `AAAA-MM-DD`. Una fila que no es el tipo es
  `ErrorKind.Decode`.

Base de datos, pool y `use`:

- `open` elige el driver por el esquema de la URL: `sqlite:ruta`,
  `sqlite::memory:`, `postgres://` o `postgresql://`, `mysql://` o
  `mariadb://`; otro necesita `driver:`. Abre una conexión enseguida, así que
  una URL que no sirve falla ahí. Una base de datos en memoria de SQLite tiene
  una conexión, porque cada conexión tendría la suya. Si se pierde la única
  conexión de una base de SQLite en memoria, las operaciones siguientes dan
  `ErrorKind.Connection` hasta que se abra otra base.
- Un `Database` es un pool que comparten sus copias: hasta `connections`
  tareas ejecutan a la vez, cada una en una conexión; las demás esperan. Una
  conexión cuyo error es de `Connection` se cierra en vez de volver al pool.
- `use` envuelve cada sentencia, como `App.use` envuelve cada petición: el
  middleware recibe el `Statement` y `next`, que lo ejecuta; puede medirlo,
  trazarlo, cambiarlo o rechazarlo, y termina con `outcome?`. El primero que
  se añade es el más externo. `Statement` da el texto con las marcas del
  driver, los parámetros, la operación, y el sistema (`sqlite`,
  `postgresql`, `mysql`, como lo nombra OpenTelemetry), el nombre y el host de
  la base de datos. Una copia de un `Database` con otro `use` comparte el
  pool.
  Una lectura con `rows` es una sola sentencia, `Operation.Rows`, cuyo `next`
  dura desde que la consulta se abre hasta que se cierra y da las columnas sin
  filas. Repetir `next` es un error si la consulta llegó a abrirse. Un error
  posterior a la apertura llega al programa aunque el middleware lo oculte.

Transacciones y migraciones:

- `transaction` ejecuta `work` en una conexión con `BEGIN`, y hace `COMMIT` si
  termina bien y `ROLLBACK` si falla o entra en pánico, y entonces el pánico
  sigue. `work` recibe un `Database` que ejecuta en esa conexión, así que una
  función que toma un `Database` trabaja dentro; una transacción dentro de
  otra es un `SAVEPOINT`, que se libera o se deshace.
- El middleware puede añadir comentarios a las sentencias con las que
  `transaction` abre y termina una transacción o un savepoint. De ellas solo
  puede cambiar el `BEGIN`, por otra que también abra una transacción.
  Cualquier otro cambio da `ErrorKind.Other`: el del `BEGIN`, sin llamar a
  `work`; los demás, sin enviar la sentencia, y la transacción o el savepoint
  se deshace.
- El `Database` que recibe `work`, y sus copias, solo sirven mientras se
  ejecuta esa llamada, también desde otras tareas. Cuando `work` termina,
  por éxito, error, cancelación, vencimiento del plazo o pánico, deja de
  admitir operaciones y se espera a las ya empezadas antes de terminar la
  transacción. Una operación es la llamada pública completa, con su
  middleware y la lectura de sus filas.
  `rows` es la excepción: al terminar `work` no se espera a que se lean las
  filas que quedan, sino que se cierra la consulta, y el último elemento es
  `transaction expired`. Mientras está abierta necesita el uso exclusivo de la
  transacción: abrirla con otra operación en curso, o ejecutar otra sentencia
  antes de cerrarla, da `ErrorKind.Other`.
  Usar el `Database` después, también mediante un `next` de middleware
  guardado, da `ErrorKind.Other` con `transaction expired`. Un savepoint
  sigue la misma regla con su propio `work`; abrirlo mientras otra
  operación está en curso, o usar la transacción exterior mientras está
  abierto, da `ErrorKind.Other` con `a savepoint needs exclusive use of the
  transaction`. Cada rollback tiene un plazo propio de cinco segundos,
  también si se debe a un error, una cancelación, el vencimiento del plazo
  o un pánico. Si la base de datos termina la transacción antes que
  `transaction`, las operaciones siguientes y la transacción dan
  `ErrorKind.Other` con la sentencia que la terminó, y nada de lo que `work`
  escriba después queda. La terminan, en SQLite, `OR ROLLBACK`,
  `RAISE(ROLLBACK)`, una escritura interrumpida cuando ya tiene su bloqueo, que
  deshace la transacción entera aunque haya un savepoint abierto, o un error grave por el que SQLite
  puede deshacerla, como el disco lleno o un fallo de lectura o escritura; en MySQL,
  un interbloqueo o una sentencia de definición, también una que falla, y el
  error dice entonces que las definiciones van fuera de una transacción; y en
  los tres, un `COMMIT` o un `ROLLBACK` que ejecute `work`, aunque el mismo
  texto abra después otra transacción, que se deshace.
  El error de la sentencia que la terminó llega como es: un interbloqueo que
  `work` devuelve sigue siendo `ErrorKind.Conflict`. En un texto con varias
  sentencias, las que siguen a la que terminó la transacción ya se han
  ejecutado. No se detectan un `ROLLBACK AND CHAIN` en PostgreSQL y MySQL ni,
  solo en MySQL, un `COMMIT AND CHAIN`, un `BEGIN` o un `START TRANSACTION`, que
  allí confirman la transacción abierta: todos abren otra al terminar la
  primera, y lo que `work` escribe después queda en esa otra, que `transaction`
  termina. Una conexión cuyo estado se desconoce se descarta, y un commit de
  resultado incierto no se reintenta.
- `migrate` aplica los archivos `.sql` de un árbol de `std.fs` (10.5) en el
  orden de sus nombres, cada uno una vez, entero y en una transacción, y
  guarda en la tabla `tondo_migrations` su nombre, un SHA-256 y cuándo; un
  archivo aplicado que cambió es un error que pide uno nuevo. En MySQL una
  sentencia de definición confirma la transacción, como en cualquiera de las
  tres un `COMMIT` del propio archivo. Si un archivo así termina bien, su fila
  de `tondo_migrations` se escribe en la transacción que el archivo deje
  abierta, y si no deja ninguna, en una aparte; si falla a medias, no se
  registra, `migrate` se detiene ahí y el error dice que parte del archivo queda
  hecha. Si el proceso termina entre un archivo que confirmó por su cuenta y su
  fila, la siguiente ejecución lo aplica otra vez.
- Una sentencia sin parámetros que no es una consulta puede tener varias,
  que se ejecutan en orden. PostgreSQL usa el protocolo simple y MySQL,
  `COM_QUERY` con varias sentencias. Si el texto falla o se interrumpe dentro
  de una transacción que él mismo empezó, esa transacción se deshace antes de
  que la conexión vuelva al pool. Una sentencia o un texto que termina bien
  fuera de `transaction` y deja una transacción abierta también se deshace, y
  da `ErrorKind.Other` con un mensaje que pide usar `transaction`; en MySQL,
  solo con `autocommit` activo, porque sin él la abre cualquier sentencia. En
  SQLite, `affected` y `lastId`
  corresponden a la última sentencia ejecutada, aunque sea de definición.
  `affected` cuenta las filas que cambió directamente, sin las que cambian
  sus triggers ni las cascadas de claves foráneas. `lastId` da el último
  identificador de fila que insertó directamente, incluido el cero. Da
  `none` si no insertó filas, si el destino es una vista, una tabla virtual
  o una tabla `WITHOUT ROWID`, o si un trigger de la sentencia puede
  insertar en la misma tabla. Para pedir una clave concreta, se usa
  `RETURNING` con una consulta.

Drivers:

- SQLite está en el runtime y ejecuta en los hilos del host, con claves
  ajenas activadas y una espera de cinco segundos a un bloqueo. Una
  cancelación o un plazo que vence interrumpe la sentencia en curso, también
  mientras espera un bloqueo, y la conexión sigue en uso. De las sentencias
  con las que `transaction` abre y termina una transacción o un savepoint,
  solo se puede interrumpir la espera de un bloqueo al abrir la transacción,
  antes de que esta empiece. En un `defer` solo interrumpe el plazo de un
  `within` en el que se entró durante un `defer`. Con `--schedules`, al grabar
  y al repetir la grabación solo se interrumpen esas esperas de bloqueo,
  tanto de las sentencias ordinarias como de la apertura. La repetición
  conserva el resultado de la espera grabada. Un programa que no importa
  `std.sql` no lo enlaza. Con `rows`, la consulta
  avanza según se piden sus filas, también en esas ejecuciones, donde salir
  del bucle la detiene tras las ya pedidas.
- PostgreSQL (protocolo 3) y MySQL (protocolo 4.1, también MariaDB) están
  escritos en Tondo sobre `std.net`. Abrir una conexión con cualquiera de los
  dos tiene diez segundos en total, con TLS y la autenticación; después da
  `ErrorKind.Connection`. Cada conexión prepara una sentencia la primera vez
  que la ve y la guarda, hasta 512; los parámetros van en texto salvo los
  bytes, y las columnas en binario para los tipos que el driver lee. En
  PostgreSQL, una sentencia guardada cuya tabla cambió se prepara de nuevo una
  vez, fuera de una transacción.
- En PostgreSQL y MySQL, si una cancelación o un plazo interrumpe una sentencia,
  el driver descarta la conexión. Dedica hasta un segundo adicional a pedir
  desde otra conexión que el servidor detenga la sentencia. En MySQL solo
  pide cerrar la conexión original si el servidor puede identificarla por
  su número y el atributo que el driver envió al abrirla. Si no puede
  identificarla o el servidor no responde, la sentencia puede seguir
  ejecutándose. En ambos motores el resultado de una escritura interrumpida
  es incierto.
- TLS: `sslmode` en PostgreSQL y `ssl-mode` en MySQL valen `disable`
  (`disabled`), `prefer` (`preferred`, por defecto) o `require`
  (`required`, y `verify-ca` y `verify-full`); con `sslrootcert` (`ssl-ca`)
  y sin modo, `require`; `prefer` usa TLS cuando el servidor lo ofrece, salvo
  con un servidor en esta máquina (`localhost` o una dirección de loopback),
  al que no llega ninguna red. TLS siempre
  verifica el certificado y el nombre del servidor, con las autoridades del
  sistema y la de `sslrootcert` (`ssl-ca`); un certificado que no se
  verifica es un error que dice cuál de los dos dar.
- PostgreSQL se autentica con SCRAM-SHA-256, MD5 o contraseña; MySQL con
  `caching_sha2_password`, que sin TLS sella la contraseña con RSA-OAEP y la
  clave pública del servidor, `mysql_native_password` y
  `mysql_clear_password`. Sin TLS, ninguno de los dos envía a otra máquina la
  contraseña, ni sellada con una clave que manda el servidor, salvo que la URL
  diga `sslmode=disable` o `ssl-mode=disabled`: es un `ErrorKind.Connection`.
- Los errores llevan su clase por el SQLSTATE de PostgreSQL, el número de
  MySQL o el código extendido de SQLite, que `code` da, y `constraint` la
  restricción o la columna que nombran.
- Un paquete da otro driver como un `Driver`: `connect` abre una conexión a
  una URL, `placeholder` escribe la marca del parámetro en una posición desde
  1, `identifier` cita un nombre y `place` da el nombre y el host de la base
  de datos de una URL.
- En PostgreSQL, `rows` abre un portal y le pide un número de filas cada vez.
  En MySQL abre un cursor: el servidor hace el resultado entero antes de la
  primera fila y lo guarda, y el programa pide sus filas por partes. Una
  sentencia para la que MySQL no abre cursor, como `SHOW` o `CALL`, se lee
  según llega.
  El driver de un paquete da `Connection.rows`, que abre un `Cursor`: `next`
  da las filas que hayan llegado, esperando al menos una, y ninguna al final;
  `close` termina la consulta donde esté y deja la conexión lista para la
  siguiente sentencia. Si el programa deja de leer antes del final, lo que
  quede de `next` y `close` tienen cinco segundos entre los dos, y después la
  conexión se descarta. Sin `Connection.rows`, `run` lee todas las filas antes
  de dar la primera.

### 14.38 `std.image`

`std.image` lee, cambia y escribe imágenes PNG, JPEG, GIF y WebP: los
tamaños y recortes que un sitio hace de ellas, como miniaturas y portadas. El
runtime decodifica, codifica y cambia los píxeles en los hilos del host; un
programa que no importa el módulo no lo enlaza.

~~~tondo
import std.image

fn main(): !image.ImageError {
    let photo = image.open("photo.jpg")?
    photo.fit(800, 600).save("photo-800.webp")?
    photo.fill(200, 200, anchor: image.Anchor.Top).save("avatar.jpg", quality: 80)?
}
~~~

~~~tondo pseudocode
pub enum Format { Png, Jpeg, Gif, WebP }
pub fn Format.of(path: String): Format?
pub type ImageError = { message: String }
pub type Info = { format: Format, width: Int, height: Int }
pub type Color = { red: Int, green: Int, blue: Int, alpha: Int }
pub fn Color.rgb(red: Int, green: Int, blue: Int): Color
pub fn Color.hex(text: String): Color ! ImageError
pub enum Filter { Nearest, Linear, CatmullRom, Lanczos }
pub enum Anchor { Center, Top, Bottom, Left, Right, TopLeft, TopRight, BottomLeft, BottomRight }

pub type Image
pub type ImageLimits = { maxDecodedBytes: Int }
pub const ImageLimits.Default: ImageLimits                  // 512 MiB
pub fn read(bytes: Array[Byte], limits: ImageLimits = ImageLimits.Default): Image ! ImageError
pub fn open(path: String, limits: ImageLimits = ImageLimits.Default): Image ! ImageError
pub fn info(bytes: Array[Byte]): Info ! ImageError
pub type Exif = { date: time.DateTime?, latitude: Float?, longitude: Float?, camera: String?,
    orientation: Int, tags: Map[String, String] }
pub fn exif(bytes: Array[Byte]): Exif?
pub fn blank(width: Int, height: Int, color: Color): Image
pub fn fromPixels(width: Int, height: Int, pixels: Array[Byte]): Image ! ImageError
pub fn Image.width(self): Int
pub fn Image.height(self): Int
pub fn Image.format(self): Format?
pub fn Image.resize(self, width: Int? = none, height: Int? = none, filter: Filter = Filter.Lanczos): Image
pub fn Image.fit(self, width: Int, height: Int, filter: Filter = Filter.Lanczos): Image
pub fn Image.fill(self, width: Int, height: Int, anchor: Anchor = Anchor.Center,
    filter: Filter = Filter.Lanczos): Image
pub fn Image.crop(self, x: Int, y: Int, width: Int, height: Int): Image
pub fn Image.rotate(self, degrees: Int): Image
pub fn Image.flipHorizontal(self): Image
pub fn Image.flipVertical(self): Image
pub fn Image.grayscale(self): Image
pub fn Image.blur(self, sigma: Float): Image
pub fn Image.overlay(self, top: Image, x: Int, y: Int): Image
pub fn Image.pixel(self, x: Int, y: Int): Color?
pub fn Image.pixels(self): Array[Byte]
pub fn Image.adjust(self, brightness: Float = 0.0, contrast: Float = 0.0, saturation: Float = 0.0,
    gamma: Float = 1.0, hue: Float = 0.0): Image
pub fn Image.invert(self): Image
pub fn Image.sepia(self, amount: Float = 100.0): Image
pub fn Image.sharpen(self, sigma: Float = 1.0, amount: Float = 1.0): Image
pub fn Image.pixelate(self, size: Int): Image
pub fn Image.opacity(self, alpha: Float): Image
pub fn Image.colors(self, count: Int = 3): Array[Color]
pub fn Image.encode(self, format: Format, quality: Int = 85): Array[Byte] ! ImageError
pub fn Image.save(self, path: String, quality: Int = 85): Unit ! ImageError
~~~

- Una `Image` no cambia: cada operación da otra, y sus copias comparten los
  píxeles.
- `read` reconoce el formato por los primeros bytes y gira la imagen como
  dice su orientación EXIF, así que una foto sale derecha; de una animación
  lee el primer cuadro. `info` da el formato y el tamaño, ya orientado, sin
  decodificar los píxeles. `format` es el formato del que se leyó, y `none`
  para una que hizo el programa.
- Una imagen cuya cabecera declara más píxeles de los que caben en
  `limits.maxDecodedBytes`, cuatro bytes cada uno, se rechaza antes de
  reservarlos, con un `ImageError` que lo dice (7.4.1): unos pocos bytes
  pueden declarar gigabytes.
- `resize` con un lado calcula el otro conservando la proporción; con los
  dos, estira. `fit` la reduce, si hace falta, para que quepa en el
  rectángulo conservando la proporción, y nunca la agranda. `fill` la
  escala para cubrir el rectángulo y recorta lo que sobra, conservando la
  parte que dice `anchor`. `crop` recorta a lo que la imagen tiene. `Lanczos`
  es el filtro por defecto; `Nearest` conserva los bordes del pixel art.
- `rotate` gira en sentido horario un múltiplo de 90 grados, también
  negativo; otro ángulo es un pánico. `overlay` dibuja otra imagen encima,
  mezclada por su alfa. `pixel` da el color de un pixel, o `none` fuera de la
  imagen.
- `pixels` da los píxeles, cuatro bytes cada uno, rojo, verde, azul y alfa,
  por filas desde arriba a la izquierda, y `fromPixels` hace una imagen de
  ellos; si no son `width * height * 4`, es un `ImageError` que dice
  cuántos hacen falta.
- `adjust` cambia los colores en las escalas de los filtros de Hugo:
  `brightness` y `contrast` de -100 a 100, `saturation` de -100 a 500,
  `gamma` mayor que 0, donde 1 no cambia nada y más aclara, y `hue` gira el
  tono de -180 a 180 grados. Se aplican en ese orden, y lo que no se da no
  cambia. `invert` da el negativo, `sepia` tiñe en sepia por `amount` por
  ciento, `sharpen` suma `amount` veces la diferencia con un desenfoque de
  `sigma`, `pixelate` pinta cuadrados de `size` píxeles de su color medio y
  `opacity` multiplica el alfa. El alfa no cambia salvo en `opacity`.
- `colors` da hasta `count` colores que cubren la mayor parte de la imagen,
  el que más primero, cada uno lo bastante distinto de los otros: para un
  fondo o un hueco mientras carga. Los píxeles casi transparentes no
  cuentan.
- `encode` escribe JPEG con una `quality` de 1 a 100 y sin alfa, y WebP con
  pérdida a esa `quality`, con alfa, o sin pérdida con `quality: 100`; `save` elige el formato por la extensión del path (`.png`, `.jpg`
  o `.jpeg`, `.gif`, `.webp`) y otra es un error que las nombra.
- `exif` lee el EXIF de una imagen JPEG, PNG, WebP, TIFF o HEIF, como el
  `.Exif` de Hugo, o `none` si no lo tiene: `date`, el momento de la foto en
  UTC, desde `DateTimeOriginal` (o `DateTime`) en el offset de
  `OffsetTimeOriginal` (u `OffsetTime`), o como UTC sin él; `latitude` y
  `longitude` en grados, el sur y el oeste negativos; `camera`, la marca y el
  modelo sin repetir la marca; `orientation`, de 1 (derecha) a 8 como la
  numera EXIF, que `read` aplica; y `tags`, cada etiqueta de la imagen
  principal por su nombre con su valor como texto, salvo `MakerNote`.

### 14.39 `std.acme`

`std.acme` da a un servidor los certificados de una autoridad ACME (RFC
8555), como Let's Encrypt, que obtiene y renueva solo mientras corre. La
autoridad comprueba cada nombre con TLS-ALPN-01 (RFC 8737), que el propio
servidor responde en su puerto, así que no hace falta nada más alcanzable.

~~~tondo
import std.acme
import std.http

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/", _ => http.Reply.text("hello"))
    app.listen(port: 443, tls: acme.tls(["example.com", "www.example.com"], email: "me@example.com"))?
}
~~~

~~~tondo pseudocode
pub const LetsEncrypt: String
pub const LetsEncryptStaging: String
pub type AcmeError = { message: String }
pub fn tls(domains: Array[String], email: String, directory: String = LetsEncrypt,
    cache: String? = none, trust: String? = none): net.Tls
~~~

- `tls` da el `Tls` de unos `net.Certificates` (14.4.6) y deja una tarea
  separada que los mantiene: muestra el certificado guardado mientras le
  queda más de un tercio de su vida, 30 días de 90 o 2 de los 6 de uno
  corto; si no, espera a que un servidor los muestre, pide
  uno para `domains`, el primero su sujeto, y lo guarda y lo muestra. Mira
  de nuevo cada 12 horas. Un intento que falla se escribe en el log y se
  repite, con esperas que doblan desde un minuto hasta seis horas; hasta el
  primer certificado, los handshakes fallan. Una lista vacía de dominios es
  un pánico.
- La cuenta es una clave ECDSA P-256 guardada en `cache`, por defecto en el
  directorio de caché del usuario, en una carpeta por el host de
  `directory`, con los certificados y sus claves, que solo su dueño lee.
  `email` es a quien la autoridad escribe sobre ellos. `trust` es la
  autoridad del certificado del propio directorio, para uno de pruebas.
- Las peticiones van firmadas con JWS y ES256, con el nonce que la autoridad
  da, y uno que rechaza se cambia, hasta cuatro veces. La petición del certificado
  (PKCS #10) y el certificado de TLS-ALPN-01 se escriben en DER en Tondo;
  este último se muestra solo a quien pide `acme-tls/1` para ese nombre, y
  hasta que la comprobación termina.

### 14.40 `std.graphql`

`std.graphql` hace un servidor de GraphQL de los tipos del programa: los
campos y los métodos `pub` del tipo de la consulta, y de cada tipo que dan,
son los campos del esquema, y los parámetros de un método sus argumentos;
los métodos de la mutación son las mutaciones. Las consultas se leen y se
ejecutan en Tondo por reflexión (14.8), con introspección, así que las
herramientas de GraphQL leen el esquema.

~~~tondo
import std.graphql
import std.http

/// A book of the library.
pub type Book = { id: Int, title: String }

/// What the API answers.
pub type Library = { books: Array[Book] }

/// The books whose title has the text.
pub fn Library.matching(self, text: String): Array[Book] {
    self.books.filter(book => book.title.contains(text))
}

fn main(): !http.HttpError {
    let schema = graphql.schema(Library { books: [Book { id: 1, title: "Dune" }] })
    var app = http.App()
    app.post("/graphql", schema.handler())
    app.get("/graphql", schema.handler())
    app.listen(port: 8080)?
}
~~~

~~~tondo pseudocode
pub type Schema
pub type GraphqlLimits = { maxNestingDepth: Int }
pub const GraphqlLimits.Default: GraphqlLimits              // 128
pub fn schema[Q: reflect.Reflect + Send](query: Q, limits: GraphqlLimits = GraphqlLimits.Default): Schema
pub fn Schema.mutation[M: reflect.Reflect + Send](self, root: M): Schema
pub fn Schema.sdl(self): String
pub fn Schema.execute(self, document: String, variables: Map[String, json.Value] = [:],
    operation: String? = none): json.Value
pub fn Schema.handler(self): fn(http.Request): http.Reply ! http.Problem
~~~

- Los tipos raíz se llaman `Query` y `Mutation`. Un record es un tipo objeto
  con su nombre sin el módulo; sus campos que la reflexión no lleva por
  opacos no son del esquema, y sus métodos que leen su valor (`self`) son
  campos con argumentos. Un record que es parámetro es un tipo de entrada,
  que termina en `Input` cuando su nombre es también el de una salida. Un
  enum sin payloads es un enum; un opcional admite null y lo demás no; un
  `Array` o un `Set` es una lista; un `T ! E` es su `T`. `Int` es `Int`,
  aunque Tondo lo tenga de 64 bits, `Float` es `Float`, `String` y `Char`
  son `String`, `Bool` es `Boolean`; `time.DateTime`, `math.Decimal` y
  `math.BigInt` son escalares con su texto, y `uuid.Uuid` es `ID`. Otro tipo
  es el escalar `JSON`. Los `///` son las descripciones. Un campo o una
  variante con `@name("texto")` se llama así en el esquema, como en
  `std.json`: `@name("ADMIN")` da a un enum los valores en mayúsculas que
  acostumbra GraphQL.
- Un argumento es opcional si su tipo lo es: el valor por defecto de un
  parámetro no se ve. Un valor de entrada se lee como lee `std.mcp` sus
  argumentos, y uno que no encaja es un error del campo.
- `execute` ejecuta la operación nombrada, o la única del documento, con
  sus variables, y da `{"data": ..., "errors": [...]}`: un error del método
  o de un argumento deja el campo en null y escribe su mensaje, sus
  `locations` y su `path`; si el campo no admite null, el null sube al
  primero que lo admite. Un documento que no se lee, una operación que no
  está o una variable obligatoria que falta dan solo `errors`. También los
  dan un fragmento que se extiende a sí mismo, directamente, por otro o
  dentro de un campo, que GraphQL no admite, y un documento que anida más de
  `limits.maxNestingDepth` conjuntos de selección, fragmentos en línea, listas
  u objetos, 128 por defecto, los `limits` que tomó `schema`. Un
  fragmento se recoge una vez por conjunto de selección, como en el
  `CollectFields` de GraphQL: extenderlo otra vez no añade campos ni
  trabajo. Hay
  fragmentos, fragmentos en línea, alias, `@skip`, `@include`, variables con
  valores por defecto y `__typename`; no hay suscripciones.
- La introspección (`__schema`, `__type`) describe el esquema, y `sdl` lo
  escribe en el lenguaje de los esquemas de GraphQL.
- `handler` responde un `POST` de JSON con `query`, `variables` y
  `operationName`, o un `GET` con ellos en la query string; un `GET` de un
  navegador sin consulta recibe GraphiQL.


### 14.41 `std.grpc`

`std.grpc` sirve y llama servicios de gRPC sobre HTTP/2, y los sirve también
a gRPC-Web y a Connect. Cada `service` de un
archivo `.proto` (14.12) da un trait con sus llamadas, una función que hace
de un valor que lo implementa el `Service` que `App.grpc` sirve, y un
cliente. Los mensajes son los de `std.protobuf`, y una llamada que falla da
un `Status`.

~~~proto
// src/api/users.proto
syntax = "proto3";
package users.v1;

message GetUser { int64 id = 1; }
message User { int64 id = 1; string name = 2; }

service UserService {
  rpc Get(GetUser) returns (User);
  rpc Watch(GetUser) returns (stream User);
}
~~~

~~~tondo
import std.grpc
import std.http
import app.api.users

type Users = { names: Map[Int, String] }

impl users.UserService for Users {
    fn get(self, request: users.GetUser): users.User ! grpc.Status {
        match self.names.get(request.id) {
            some(name) => users.User { id: request.id, name }
            none => fail grpc.Status { code: grpc.Code.NotFound, message: "no user {request.id}" }
        }
    }

    fn watch(self, request: users.GetUser, out: Sender[users.User]): !grpc.Status {
        out.send(self.get(request)?)
    }
}

fn main(): !http.HttpError {
    var app = http.App()
    app.grpc(users.userService(Users { names: [7: "Ada"] }))
    app.listen(port: 50051)?
}

// Y un cliente:
let client = users.UserServiceClient.connect("http://localhost:50051")?
let user = within time.seconds(2) { client.get(users.GetUser { id: 7 }) }?
for each in client.watch(users.GetUser { id: 7 }) {
    console.println(each?.name)
}
~~~

~~~tondo pseudocode
pub enum Code { Ok, Cancelled, Unknown, InvalidArgument, DeadlineExceeded, NotFound, AlreadyExists,
    PermissionDenied, ResourceExhausted, FailedPrecondition, Aborted, OutOfRange, Unimplemented,
    Internal, Unavailable, DataLoss, Unauthenticated }
pub fn Code.number(self): Int
pub fn Code.of(number: Int): Code
pub type Status = { code: Code, message: String = "", details: Array[protobuf.Any] = [] }
pub fn Status.from[E: Display](error: E): Status

pub type Call = { method: String, metadata: Map[String, String], peer: String, timeout: time.Duration? }
pub fn call(): Call
pub fn setHeader(name: String, value: String)
pub fn setTrailer(name: String, value: String)

pub type Service = { name: String, methods: Array[Method], files: Array[protobuf.FileDescriptor] = [],
                     limits: GrpcLimits = GrpcLimits.Default }
pub type Method = { name: String, handler: fn(ServerCall): !Status, noSideEffects: Bool = false }
pub type ServerCall
pub fn ServerCall.receive[T: protobuf.Message](self): T? ! Status
pub fn ServerCall.send[T: protobuf.Message](self, message: T): !Status
pub fn unary[In, Out](call: ServerCall, method: fn(In): Out ! Status): !Status
pub fn serverStream[In, Out](call: ServerCall, method: fn(In, Sender[Out]): !Status): !Status
pub fn clientStream[In, Out](call: ServerCall, method: fn(Stream[In]): Out ! Status): !Status
pub fn bidiStream[In, Out](call: ServerCall, method: fn(Stream[In], Sender[Out]): !Status): !Status
pub enum Direction { Received, Sent }
pub fn Service.onCall(self, interceptor: fn(Call, fn(): !Status): !Status): Service
pub fn Service.onMessage(self, observer: fn(Call, Direction, reflect.Value)): Service
pub fn Service.compress(self): Service
pub type GrpcLimits = { maxMessageBytes: Int }
pub const GrpcLimits.Default: GrpcLimits                    // 16 MiB

pub type Stream[T]                                          // Iterator[T ! Status]
pub type Channel
pub enum Compression { None, Gzip }
pub enum Balancing { PickFirst, RoundRobin }
pub fn connect(target: String, trust: String = "", certificate: String = "", key: String = "",
    compression: Compression = Compression.None, balancing: Balancing = Balancing.PickFirst,
    limits: GrpcLimits = GrpcLimits.Default): Channel ! Status
pub fn Channel.unary[In, Out](self, path: String, request: In, metadata: Map[String, String] = [:]): Out ! Status
pub fn Channel.serverStream[In, Out](self, path: String, request: In, metadata: Map[String, String] = [:]): Stream[Out]
pub fn Channel.clientStream[In, Out](self, path: String, metadata: Map[String, String] = [:]): Upload[In, Out]
pub fn Channel.bidiStream[In, Out](self, path: String, metadata: Map[String, String] = [:]): Duplex[In, Out]
pub fn Channel.onCall(self, interceptor: fn(Call, fn(Call): !Status): !Status): Channel
pub fn Channel.onMessage(self, observer: fn(Call, Direction, reflect.Value)): Channel

pub enum ServingStatus { Unknown, Serving, NotServing, ServiceUnknown }
pub type Health
pub fn Health(): Health
pub fn Health.set(self, service: String, status: ServingStatus)
pub fn Health.service(self, limits: GrpcLimits = GrpcLimits.Default): Service
pub fn reflection(services: Array[Service], limits: GrpcLimits = GrpcLimits.Default): Service
pub type Upload[In, Out]
pub fn Upload.send(self, message: In): !Status
pub fn Upload.finish(self): Out ! Status
pub type Duplex[In, Out]
pub fn Duplex.send(self, message: In): !Status
pub fn Duplex.closeSend(self)
pub fn Duplex.replies(self): Stream[Out]
pub fn Duplex.headers(self): Map[String, String]
pub fn Duplex.trailers(self): Map[String, String]
~~~

- **Lo que da un `service`.** `service UserService` da el trait
  `UserService`, con un método por `rpc`, en camelCase como los campos, cuya
  forma depende del streaming: `fn get(self, request: In): Out ! grpc.Status`;
  con stream del servidor, `fn watch(self, request: In, out: Sender[Out]):
  !grpc.Status`; con stream del cliente, `fn upload(self, input:
  grpc.Stream[In]): Out ! grpc.Status`; y con los dos, `fn chat(self, input:
  grpc.Stream[In], out: Sender[Out]): !grpc.Status`. `userService(value,
  limits:)` da el `grpc.Service` de un valor que lo implementa, con los
  `limits` de los mensajes de sus clientes, y `UserServiceClient` es su
  cliente: `connect(target, trust)`, u `on(channel)` sobre un canal que
  comparte con otros, con un método por llamada que admite además
  `metadata`. Una llamada unaria da `Out ! grpc.Status`; una con stream del
  servidor, `grpc.Stream[Out]`; una con stream del cliente,
  `grpc.Upload[In, Out]`; y una con los dos, `grpc.Duplex[In, Out]`. El
  compilador comprueba que el valor implementa cada llamada con su forma.
- **Servidor.** `App.grpc` añade un `POST` por llamada en
  `/{paquete}.{servicio}/{llamada}`, así que gRPC comparte el puerto con las
  demás rutas, en HTTP/2 con TLS o sin él. Cada llamada corre su método en
  una tarea propia: sus mensajes salen mientras los envía, las cabeceras con
  el primero o al terminar, y el status en los trailers: `grpc-status`,
  `grpc-message` y, si tiene `details`, `grpc-status-details-bin`, un
  `google.rpc.Status`. Un método que falla termina con su `Status`, y uno que
  entra en pánico con `Internal` y el mensaje del pánico. Otro error se
  convierte con `result.mapErr(grpc.Status.from)?`, que da `Internal` con su
  texto, como `http.Problem.from` da un 500. Una petición que no
  es un mensaje del tipo da `InvalidArgument`; una comprimida,
  `Unimplemented`; una llamada que el servidor no tiene, `Unimplemented`
  también, por su 404. Si el cliente se va, antes de la respuesta o
  durante ella, la tarea del método se cancela (lenguaje 11.15): sus esperas
  terminan y corren sus `defer`, y el servidor sigue con las demás.
- **gRPC-Web.** Las mismas rutas responden a gRPC-Web, el gRPC que envía un
  navegador, también sobre HTTP/1.1: una petición con `Content-Type`
  `application/grpc-web` o `application/grpc-web+proto` recibe
  `application/grpc-web+proto`, con los mismos mensajes y, en lugar de
  trailers de HTTP, un último frame con el bit `0x80` cuyo contenido son los
  trailers, el status incluido, como líneas `nombre: valor` de HTTP/1. Con
  `application/grpc-web-text`, la petición y la respuesta van en Base64:
  cada trozo que el cliente envía puede llevar su relleno, y cada frame de
  la respuesta va en Base64 por separado, con el suyo. Una página de otro
  origen necesita además `App.cors`.
- **Connect.** Las mismas rutas responden también al protocolo de Connect,
  sobre HTTP/1.1 o HTTP/2, con sus mensajes en bytes de protobuf o en el JSON
  de proto3 (14.12). Una llamada unaria es una petición y una respuesta de
  HTTP: `Content-Type` `application/proto` o `application/json`, el mensaje
  solo, sin frame, comprimido según `Content-Encoding`, y el plazo en
  `Connect-Timeout-Ms`. La respuesta es el mensaje, comprimido con gzip si el
  servicio comprime y la petición lo acepta en `Accept-Encoding`; un fallo
  es su JSON, `{"code": "not_found", "message": ..., "details": [{"type":
  ..., "value": ...}]}`, con el estado de HTTP de su código (400, 401, 403,
  404, 409, 429, 499, 500, 501, 503 o 504). Las cabeceras de la llamada van
  como cabeceras y sus trailers como cabeceras `trailer-<nombre>`. Un método
  con `option idempotency_level = NO_SIDE_EFFECTS` tiene `noSideEffects` y
  responde también a `GET`, con el mensaje en la query: `message`, en Base64
  para URLs con `base64=1`, `encoding` (`proto` o `json`) y `compression`.
  Un stream usa `application/connect+proto` o `application/connect+json`,
  con frames como los de gRPC, comprimidos según `Connect-Content-Encoding`,
  y termina con un frame marcado `0x02` cuyo contenido es JSON: `error`, si
  falló, y `metadata`, sus trailers. Un JSON con campos que el mensaje no
  tiene se lee sin ellos, como lo leen los servidores de Connect.
- **Datos de la llamada.** `grpc.call()` da, en el método y en lo que este
  llama, el método, la metadata de la petición sin las cabeceras de HTTP y de
  gRPC, gRPC-Web y Connect (`content-type`, `content-length`, `te`,
  `user-agent`, `grpc-timeout`, `grpc-encoding`, `grpc-accept-encoding`,
  `x-grpc-web`, `x-user-agent`, `content-encoding`, `accept-encoding`,
  `connect-protocol-version`, `connect-timeout-ms`,
  `connect-content-encoding`, `connect-accept-encoding`), la dirección del cliente y el tiempo que quedaba;
  fuera de un método, una `Call` vacía. `setHeader` pone metadata en las
  cabeceras de la respuesta, antes del primer mensaje, y `setTrailer` en sus
  trailers, con el status. Los valores de los nombres que acaban en `-bin`
  van en base64, como viajan.
- **Compresión.** Clientes y servidores leen siempre los mensajes
  comprimidos con gzip y lo anuncian en `grpc-accept-encoding`; otra
  codificación es `Unimplemented`. Solo comprime quien lo pide, como en
  grpc-go: un canal con `compression: Compression.Gzip` comprime lo que
  envía, y un servicio con `compress()` sus respuestas a un cliente que lee
  gzip.
- **Límites.** Cada mensaje que llega de fuera, tal como llega o una vez
  descomprimido, no pasa de `GrpcLimits.maxMessageBytes`, 16 MiB por defecto:
  los de un cliente, los `limits` de su `connect`; los de un servidor, los
  `limits` del servicio, un campo de `Service` y un parámetro de lo que lo
  construye (`userService`, `Health.service`, `reflection`), que `app.grpc`
  toma con el servicio.
  El límite es de cada mensaje y no de la llamada: `ServerLimits.maxBodyBytes`
  no corta el stream de un cliente, que dura lo que dura su llamada. Un
  mensaje que lo pasa termina la llamada como `ResourceExhausted`, con la
  frase de 7.4.1, que en los dos lados lo sube con `limits:`.
- **Plazos.** Una llamada dentro de un `within` (lenguaje 11.17) envía el
  tiempo que le queda como `grpc-timeout`, redondeado hacia arriba, y el
  método corre dentro de un `within` de ese tiempo: si se acaba, la llamada
  termina con `DeadlineExceeded`. El plazo del cliente vence antes, así que
  este recibe el `TimedOut` de su `within`.
- **Cliente.** `connect` hace un canal hacia `http://host:port`, o
  `https://host:port` con TLS, que confía en las autoridades del sistema y en
  las de `trust`, como el cliente de `std.http`; `certificate` y `key`
  presentan al cliente. El canal conecta con su primera llamada, vuelve a
  conectar si la conexión se cae y lleva sus llamadas a la vez sobre una
  conexión de HTTP/2 por dirección. Un destino de otro esquema da
  `InvalidArgument`, y uno que no responde `Unavailable`. Una respuesta sin
  `grpc-status` toma el
  código de su estado de HTTP, como lo traduce gRPC: 400 `Internal`, 401
  `Unauthenticated`, 403 `PermissionDenied`, 404 `Unimplemented`, 429, 502,
  503 y 504 `Unavailable`, y los demás `Unknown`.
- **Balanceo.** Un destino puede nombrar varios servidores separados por
  comas, `http://10.0.0.1:50051,10.0.0.2:50051`, y cada host se resuelve por
  DNS en todas sus direcciones. `balancing` dice a cuál va cada llamada:
  `PickFirst`, por omisión, las lleva todas a la primera dirección, en
  orden, que conecta, hasta que su conexión cae; `RoundRobin` conecta con
  todas y da cada llamada a la siguiente de las que responden. Una dirección
  que no conecta espera antes de volver a intentarlo, como dice gRPC: 1 s,
  1,6 veces más cada vez, hasta 2 minutos, con un 20 % al azar arriba o
  abajo, y 20 s como máximo por intento; mientras todas esperan, una llamada
  falla en el acto con `Unavailable`. El canal vuelve a resolver los hosts
  cuando una conexión cae o un intento falla, y con `RoundRobin` también
  cada 30 s, en segundo plano y sin hacer esperar a la llamada que lo
  dispara: así reparte entre los servidores que gana un nombre y deja los
  que pierde, cuyas llamadas en curso terminan.
- **Reintento transparente.** Una llamada que ningún servidor empezó se
  envía otra vez, hasta tres intentos, como hace gRPC: la que una conexión
  que se cerró no llegó a enviar, y la que un servidor rechazó antes de
  empezarla, con `REFUSED_STREAM` o por llegar tras su GOAWAY. Una llamada
  con stream del cliente solo se reintenta si no llegó a enviarse, porque
  sus mensajes ya salieron.
- **Streams.** `Stream[T]` da los mensajes según llegan, cada uno
  `T ! Status`; el fallo de la llamada es su último elemento. `Upload.send`
  envía y `finish` termina el envío y da la respuesta. `Duplex.send` y
  `closeSend` envían, `replies` da las respuestas, y `headers` y `trailers` la
  metadata del servidor una vez llegó, sin el status.
- **Interceptores.** `Service.onCall` envuelve cada llamada de un servicio:
  el interceptor recibe la `Call` y `next`, que corre el método en la tarea
  de la llamada, así que puede rechazarla con `fail`, dar contextos al
  método con `with`, medirla o cambiar su status; un pánico del método le
  llega como `Internal`, y uno del interceptor responde `Internal` diciendo
  que fue un interceptor. `Channel.onCall` envuelve cada llamada de un canal:
  `next(call)` la hace con la metadata y el plazo de la `Call` que recibe, y
  da su status cuando termina. En una llamada unaria los interceptores
  corren en la tarea de quien llama, y su fallo es el de la llamada; en un
  stream corren en una tarea propia, con los contextos de quien llama,
  mientras este lee la llamada que hizo `next`, o termina con su fallo si
  no la hicieron. El primero que se añade es el más externo, como en
  `App.use`. `onMessage` muestra cada mensaje, recibido o enviado, como un
  `reflect.Value` (14.8), con la llamada y su `Direction`; la petición de
  una llamada del cliente se ve cuando la llamada se hace. Los mensajes
  implementan `reflect.Reflect`: los de un `.proto` y los tipos de Google
  lo tienen.
- **Health.** `Health` es el servicio `grpc.health.v1.Health`, que leen los
  balanceadores y los orquestadores: `app.grpc(health.service())`, y
  `health.set(servicio, estado)` cuando cambia. El servidor, `""`, empieza
  `Serving`. `Check` da el estado de un servicio, o `NotFound` si no lo
  conoce; `List` da el de todos; `Watch` da el estado, `ServiceUnknown` si
  no lo conoce, y luego cada cambio.
- **Reflexión.** `reflection(services)` es `grpc.reflection.v1` y `v1alpha`,
  que leen herramientas como grpcurl para llamar a un servidor sin sus
  `.proto`: `app.grpc(grpc.reflection([users, health.service()]))`. Lista
  esos servicios y da por nombre de archivo o de símbolo el descriptor que
  lo declara (14.12), con los de los archivos que importa; lo que no conoce
  es `NotFound`. Un servicio de un `.proto` lleva sus `files`, y el de
  `Health` el suyo.
- **Fuera.** gRPC-Web y Connect y el balanceo entre servidores.

### 14.43 `std.model`

`std.model` recorre todos los estados que alcanza un diseño o una máquina de
estados del programa, en todos los órdenes de sus pasos, y dice qué rompe lo que
debe cumplirse, paso a paso y con cada estado del camino.

~~~tondo
pub type Step[S] = { name: String, state: S }
pub type Checked = { states: Int, steps: Int, depth: Int, never: Array[String], vacuous: Array[String] = [] }
pub type Visit = { step: String, state: String }
pub type Violation = { what: String, path: Array[Visit], loop: Array[Visit], property: String? = none }
pub fn step[S](name: String, next: S): Step[S]
pub fn check[S: Reflect + Encode + Decode](
    start: S,
    steps: fn(S): Array[Step[S]],
    holds: Array[Property[S]] = [],
    fair: Array[Fair] = [],
    ends: (fn(S): Bool)? = none,
    symmetry: (fn(S): S)? = none,
    workers: Int = 1,
    disk: String? = none,
): Checked ! Violation
pub fn machine[S: Reflect + Encode + Decode, E: Reflect + Decode, X](
    start: S,
    apply: fn(S, E): S ! X,
    events: (fn(S): Array[E])? = none,
    holds: Array[Property[S]] = [],
    fair: Array[Fair] = [],
    ends: (fn(S): Bool)? = none,
    symmetry: (fn(S): S)? = none,
    workers: Int = 1,
    disk: String? = none,
): Checked ! Violation
pub fn follows[S: Reflect + Encode + Decode](start: S, steps: fn(S): Array[Step[S]], code: fn()): Checked ! Violation
pub fn watch[S: Reflect](observe: fn(): S, holds: Array[Property[S]], code: fn()): Checked ! Violation
pub fn weak(name: String, each: Bool = false): Fair
pub fn strong(name: String, each: Bool = false): Fair
pub fn mark(name: String)
pub fn expect(checked: Checked ! Violation): Checked
pub fn every[T: Reflect + Decode](): Array[T] ! String
~~~

`check` recorre los estados que `steps` alcanza desde `start`, los más cercanos
primero, una vez cada uno. Falla en el primero que rompe un invariante de
`holds`, o sin pasos donde `ends`, si se da, dice que no debe terminar, con el
camino más corto. Después comprueba lo que viene más tarde, y falla con un
recorrido que lo rompe: el camino hasta un ciclo y el ciclo. Un recorrido da un
paso siempre que hay alguno posible, y uno sin pasos se queda en su último
estado. `symmetry` da el estado que representa a todos los que equivale, como el
mismo con las tareas numeradas de otro modo, y solo se recorre ese. `workers`
tareas calculan a la vez lo que sigue a cada estado, con el mismo resultado que
una. Con `disk`, un directorio, los estados van allí, un nivel de la búsqueda cada
vez, y en memoria queda solo una huella de cada uno, de 64 bits, y los pasos entre
ellos: dos estados distintos con la misma huella contarían como uno, con la
probabilidad de una colisión de 64 bits, como en TLC.

Las propiedades son `always(p)`, que se cumple en todo estado alcanzado;
`eventually(p)`, que todo recorrido llega a un estado donde se cumple;
`leadsTo(p, q)`; `infinitelyOften(p)`; `eventuallyAlways(p)`; `reachable(p)`,
que desde todo estado se puede llegar aún a uno donde se cumple; y
`temporal(f)`, una fórmula de lógica temporal lineal hecha con `state(p)`,
`next`, `always`, `eventually`, `until`, `implies`, `negated`, `allOf` y
`anyOf`. Cada una lleva un `name`, que dice el fallo y `Violation.property`. `fair`
nombra los pasos que no pueden quedar ignorados: `weak(paso)` se da si sigue
siendo posible, y `strong(paso)` si vuelve a serlo una y otra vez. La equidad es
de un nombre de paso: la de los pasos `"resume"` de todas las tareas juntas, que
se cumple aunque una sola los dé siempre. Para la de cada tarea, el paso lleva
la tarea en el nombre, como `"resume {t}"`, y `weak("resume", each: true)` (o
`strong`) hace justo cada paso que se llama `resume`, un espacio y más.

`machine` es `check` sobre la función que da el siguiente estado para un
evento, la misma que llama el programa, sin modelo que mantener: prueba en cada
estado cada valor de `E`, como los da `every`, salvo que `events` diga cuáles
pueden ocurrir. Un evento para el que falla no puede ocurrir ahí; uno para el
que entra en pánico rompe la máquina. `Checked.never` nombra los eventos que
ningún estado toma.

`every` da todos los valores de un tipo: de un enum cada variante con cada valor
de lo que lleva, de un record cada valor de cada campo, de un opcional `none` y
cada valor, y de un `Bool` los dos. Un número o un texto no tienen fin, y un tipo
que lleva uno falla diciendo dónde.

`mark(paso)` dice que el código da ese paso de su modelo. Un nombre escrito en
`mark`, `weak` o `strong` que ningún `step` del programa da, contando sus tests,
es `W1020`, que propone el más parecido: se escribió mal, o cambió en un lado
solo. Fuera de la
compilación de tests no hace nada y no cuesta nada. `follows` ejecuta `code` y
exige que cada paso que marca, en el orden en que llegan, sea un paso que el
modelo puede dar desde donde lo llevaron los anteriores; `Checked.never` nombra
los pasos del modelo que no dio. `watch` ejecuta `code` y exige las propiedades
al estado que da `observe` al empezar, en cada paso marcado y al terminar, como
un recorrido que acaba. Bajo `tondo test --schedules all` las dos lo hacen en
todos los órdenes de las tareas del código.

Un estado es cualquier valor que se codifica, y dos estados son el mismo si se
codifican igual: puede llevar arrays, maps y opcionales. Un map da el mismo
estado sea cual sea el orden en que entraron sus claves, porque de un tipo que
puede llevar uno la huella escribe en orden las claves de cada objeto.
`Queue[T]` es una cola, y `Bag[T]` una colección sin orden, igual sea cual sea
el orden en que llegaron sus elementos. `step(nombre, estado)` es el
`Step` de ese nombre. `expect` da lo comprobado, o hace fallar el test que la
llama con lo que se rompió. `Violation.property` nombra la propiedad de `holds`
que se rompió, y es `none` para un estado sin pasos, un paso que falló o un
código que se salió del modelo. `Checked.vacuous` nombra las propiedades que se
cumplieron sin decir nada, porque lo que las empieza no se dio en ningún estado,
como un `leadsTo` cuyo `when` no se cumple nunca. Cada comprobación dice a `tondo test` lo que encontró (testing 8.12).

### 14.44 `std.cpu`

`std.cpu` dice qué tiene el procesador en que corre el programa además de lo
que da el nivel para el que se compiló (7.8 del toolchain).

~~~tondo
pub enum Feature {
    Sse3, Ssse3, Sse41, Sse42, Popcnt, Avx, Avx2, Fma, Bmi1, Bmi2, Lzcnt,
    Avx512F, Avx512Dq, Avx512Vl, Avx512Bw, Pclmulqdq, Sha,
    Neon, Lse, Crc32, Pmull, Sha2,
    Aes
}
pub fn has(feature: Feature): Bool
pub fn features(): Array[Feature]
~~~

- `Feature` tiene una variante por característica: las de x64, desde `Sse3`
  hasta `Sha`; las de arm64, `Neon`, `Lse`, `Crc32`, `Pmull` y `Sha2`; y
  `Aes`, que tienen las dos.
- `has` dice si el procesador tiene la característica; `features`, todas las
  que tiene, en el orden de `Feature`.
- Con una variante escrita en la llamada, `has` se sabe al compilar: es
  `true` sin prueba alguna cuando el nivel del build tiene la característica,
  y `false` cuando es de la otra arquitectura. Un `if` cuya condición es esa
  llamada, o varias unidas con `and`, compila solo el camino que corre, así
  que el código de la otra arquitectura no entra en el programa. Esto no es
  compilación condicional (20.11 del lenguaje): el código de los dos caminos
  se comprueba en todos los targets. En otro caso `has` lee lo que el runtime
  encontró una vez, al arrancar.

### 14.45 `std.os`

`std.os` es la parte de la librería que es de cada sistema. Existe para todos
los sistemas y tiene el número de error del sistema, con el que falla una
función de C declarada `T ! os.Errno` (16.16 del lenguaje):

~~~tondo pseudocode
pub type Errno = Int32
impl Display for Errno
~~~

- `Errno` es un newtype: `error.value` es el número, y `os.Errno(2)` hace uno.
  Se muestra como el sistema lo escribe, `os error 2: No such file or
  directory`, igual que `fs.FsError.Host` muestra el mismo número.
- 7.3 sigue valiendo: estos números son de un sistema, y `std.os` es la parte
  de la librería que es por sistema.

#### `std.os.linux`

`std.os.linux` es de Linux (6.8 del lenguaje). Importarlo desde un archivo que
también es de otro sistema es `E1008`, cuyo mensaje dice que se importe desde
un archivo de Linux, `name_linux.to`, o que se limite el paquete con
`systems = ["linux"]`; `tondo check` lo encuentra en cualquier máquina, con
`on macOS:` en Linux.

- Declara lo que `tondo bind --included` (7.1 del toolchain) escribe de los
  headers `errno.h`, `fcntl.h`, `poll.h`, `signal.h`, `termios.h`,
  `unistd.h`, `sys/file.h`, `sys/ioctl.h`, `sys/mman.h`, `sys/resource.h`,
  `sys/socket.h`, `sys/stat.h`, `sys/epoll.h`, `sys/eventfd.h`,
  `sys/inotify.h` y `sys/syscall.h`, una vez por arquitectura, porque los
  números y las disposiciones cambian con ella. Conserva los nombres de C:
  `linux.O_RDONLY`, `linux.epoll_create1`, `linux.SYS_openat`.
- Las funciones que fallan dando -1 o un puntero nulo con el número de error
  del sistema, nombradas en una lista que se guarda junto a los archivos
  generados, se declaran `T ! os.Errno`; las demás, como `tondo bind` las
  declara. Llamar a cualquiera es `unsafe`, como toda llamada a C.
- `syscall` es la llamada del núcleo por su número:

~~~tondo pseudocode
pub unsafe fn syscall(number: Int, arguments: ...Int): Int ! os.Errno
~~~

- `number` es uno de `linux.SYS_...`, de la arquitectura del build. Toma hasta
  seis argumentos; más es un pánico. Falla con el número de error del núcleo.
  Es la función `syscall` de la librería de C, que da -1 y deja el número.
- macOS no tiene llamada por número: Apple no mantiene estable la interfaz de
  su núcleo, y un programa llama a la librería del sistema, con `extern fn`
  o con las declaraciones de su módulo.

#### `std.os.macos`

`std.os.macos` es de macOS y declara, como `std.os.linux`, lo que `tondo bind
--included` escribe de los headers comunes y de `sys/event.h`, una vez por
arquitectura y desde un mismo SDK. Una macro que no es un número que una
constante pueda guardar, como `FIONREAD`, que es `_IOR('f', 127, int)`, no
se declara. Las flags del modo de un terminal, las de los campos `c_iflag`,
`c_oflag`, `c_cflag` y `c_lflag` de `termios`, son constantes del tipo de
esos campos, `tcflag_t`, y se combinan con ellos sin conversión:
`mode.c_lflag & ~(unix.ICANON | unix.ECHO)`.

#### `std.os.unix`

`std.os.unix` es de Linux y de macOS, y se importa desde un archivo común.
Tiene:

- Las declaraciones de C que los cuatro targets tienen con una forma: una
  constante con su tipo, aunque su valor cambie, o con un alias del mismo
  nombre, que cada target define a su modo, como `tcflag_t`; una función con su firma,
  sin contar los nombres de sus parámetros y con cada alias escrito como lo
  que nombra; un tipo o un alias por su nombre, aunque su disposición cambie,
  como `termios`. Cada target tiene además lo que esas declaraciones nombran
  y solo él declara, como la unión que glibc pone en `termios`. Las funciones
  que toman los nombres de las llamadas seguras, como `open` o `read`, se
  quedan en `std.os.linux` y `std.os.macos`.
- Las llamadas seguras, que hacen lo que la función de C del mismo propósito
  (`open`, `read`, `write`, `lseek`, `pipe`, `dup`, `fcntl`, `ioctl`,
  `isatty`, `tcgetattr`, `tcsetattr`, `poll`, `kill`, y `mmap` con `munmap`):

~~~tondo pseudocode
pub type Fd
pub unsafe fn Fd.adopt(number: Int32): Fd
pub fn Fd.number(self): Int32
pub fn Fd.standardInput(): Fd
pub fn Fd.standardOutput(): Fd
pub fn Fd.standardError(): Fd
pub fn Fd.close(self): !os.Errno

pub fn open(path: String, flags: Int32, mode: Int32 = 0o644): Fd ! os.Errno
pub fn read(from: ref Fd, into: mut Array[Byte]): Int ! os.Errno
pub fn write(to: ref Fd, bytes: Array[Byte]): Int ! os.Errno
pub fn seek(on: ref Fd, offset: Int, from: Int32): Int ! os.Errno
pub fn pipe(): (Fd, Fd) ! os.Errno
pub fn duplicate(of: ref Fd): Fd ! os.Errno
pub fn control(on: ref Fd, command: Int32, argument: Int = 0): Int32 ! os.Errno
pub unsafe fn deviceControl(on: ref Fd, request: UInt, argument: Pointer[ffi.Void]): Int32 ! os.Errno
pub fn isTerminal(on: ref Fd): Bool
pub fn terminalMode(of: ref Fd): termios ! os.Errno
pub fn setTerminalMode(of: ref Fd, mode: termios, when: Int32): !os.Errno
pub fn poll(descriptors: mut Array[pollfd], timeout: time.Duration? = none): Int ! os.Errno
pub fn signal(pid: Int32, number: Int32): !os.Errno

pub type Mapping
pub unsafe fn Mapping.of(file: ref Fd, length: Int, protection: Int32, flags: Int32, offset: Int = 0): Mapping ! os.Errno
pub unsafe fn Mapping.anonymous(length: Int, protection: Int32, flags: Int32): Mapping ! os.Errno
pub fn Mapping.pointer(self): Pointer[Byte]
pub fn Mapping.length(self): Int
pub fn Mapping.close(self): !os.Errno
~~~

- `Fd` y `Mapping` no son `Copy` (8.10 del lenguaje): tienen un dueño, que
  cierra el descriptor o desmapea la memoria cuando su valor se va, como
  acción de salida; `close` lo hace antes y da el error del sistema. Los tres
  descriptores estándar nunca se cierran. `Fd.adopt` es `unsafe` porque el
  `Fd` cerrará un número que el programa obtuvo en otro sitio.
- `read` pone en `into`, desde su inicio, como mucho `into.length()` bytes y
  da cuántos: 0 al final de lo que hay que leer. `write` da cuántos escribió,
  que pueden ser menos.
- Los flags son números que se combinan con `|`, por los nombres de C:
  `unix.open(path, unix.O_WRONLY | unix.O_CREAT)`. `Mapping.anonymous` añade
  `MAP_ANON` a los suyos.
- Una llamada que una señal interrumpe se hace de nuevo mientras falle con
  `EINTR`; `poll` con `timeout` espera, en total, no más que ese tiempo.
- `std.fs`, `std.net` y `std.process` no cambian: son lo que un programa usa
  primero, igual en cada sistema, y `std.os` es lo que hay debajo.

### 14.46 `std.simd`

`std.simd` tiene los vectores de 18.11 del lenguaje. Estas son las funciones y
métodos de cada ancho, escritos aquí para `Vector128` y `Mask128`; `V` es un
vector de cualquier ancho con su `T`, y `M` su máscara:

~~~tondo pseudocode
pub fn Vector128[T].zero(): Vector128[T]
pub fn Vector128[T].all(value: T): Vector128[T]
pub fn Vector128[T].of(values: ...T): Vector128[T]
pub fn Vector128[T].load(values: ref Array[T], at: Int = 0): Vector128[T]
pub fn Vector128[T].lanes(): Int
pub fn Vector128[T].accelerated(): Bool

pub fn Vector128[T].lane(self, index: Int): T
pub fn Vector128[T].withLane(self, index: Int, value: T): Vector128[T]
pub fn Vector128[T].toArray(self): Array[T]
pub fn Vector128[T].store(self, into: mut Array[T], at: Int = 0)

pub fn V.min(self, other: V): V
pub fn V.max(self, other: V): V
pub fn V.abs(self): V
pub fn V.saturatingAdd(self, other: V): V      // enteros
pub fn V.saturatingSub(self, other: V): V      // enteros
pub fn V.sqrt(self): V                         // floats
pub fn V.floor(self): V                        // floats
pub fn V.ceil(self): V                         // floats
pub fn V.round(self): V                        // floats: al más cercano, empates al par
pub fn V.truncate(self): V                     // floats
pub fn V.fma(self, factor: V, addend: V): V    // floats: self * factor + addend, redondeado una vez

pub fn V.equal(self, other: V): M
pub fn V.notEqual(self, other: V): M
pub fn V.less(self, other: V): M
pub fn V.lessOrEqual(self, other: V): M
pub fn V.greater(self, other: V): M
pub fn V.greaterOrEqual(self, other: V): M

pub fn M.choose(self, whenTrue: V, whenFalse: V): V
pub fn M.any(self): Bool
pub fn M.all(self): Bool
pub fn M.count(self): Int
pub fn M.bits(self): UInt
pub fn M.lane(self, index: Int): Bool

pub fn V.sum(self): T
pub fn V.minLane(self): T
pub fn V.maxLane(self): T

pub fn V.reversed(self): V
pub fn Vector128[Byte].swizzle(self, indexes: Vector128[Byte]): Vector128[Byte]
pub fn Vector256[T].joined(lower: Vector128[T], upper: Vector128[T]): Vector256[T]
pub fn Vector512[T].joined(lower: Vector256[T], upper: Vector256[T]): Vector512[T]
pub fn Vector256[T].lower(self): Vector128[T]
pub fn Vector256[T].upper(self): Vector128[T]
pub fn Vector512[T].lower(self): Vector256[T]
pub fn Vector512[T].upper(self): Vector256[T]
pub fn Vector128[T].to[U](self): Vector128[U]
pub fn Vector128[T].cast[U](self): Vector128[U]
~~~

- Las funciones sin `self` se llaman con el tipo de los carriles escrito,
  `simd.Vector128[Float32].zero()` (11.5 del lenguaje), o sin él donde se
  espera un vector de ese ancho. `lanes()` y `accelerated()` se conocen al
  compilar; `accelerated()` es `true` para 128 bits en x64 y arm64, a cada
  nivel; para 256 bits, en el código compilado para un nivel de x64 con AVX2
  (`x86-64-v3`, `x86-64-v4`, o `native` en un procesador que lo tiene), y en
  las versiones para `x86-64-v3` de un build de release para un nivel menor
  (7.8 de la herramienta), que hacen sus operaciones con las instrucciones de
  256 bits; y `false` para 512
  bits hasta que el generador de código haga vectores de ese ancho. Un ancho
  que no está acelerado se calcula por mitades del mayor que lo está.
  `Vector[T]` es `Vector256[T]` en el código para un nivel de x64 con AVX2
  y en las versiones para `x86-64-v3` de un build de release para un nivel
  menor, y `Vector128[T]` en el resto: en arm64, en x64 sin AVX2, y en los
  builds de depuración, en vivo, de cobertura y de fuzzing, que no tienen
  versiones (18.11 del lenguaje).
- `of` recibe exactamente `lanes()` valores; otra cantidad es un error donde
  los valores se escriben en la llamada, y `P0006` con un array esparcido.
  `Vector[T]` no tiene `of`, que es un error de compilación que da `all`,
  `load` y el `of` de `Vector128[T]`: sus carriles pueden ser más en la
  versión de una función para un nivel con vectores más anchos, y los mismos
  valores escritos no llenarían los dos.
- `load` lee `lanes()` elementos desde `at` y `store` los escribe. Si el array
  tiene menos de `at + lanes()` elementos, o `at` es negativo, entran en pánico
  como un índice fuera de rango (`P0001`). `lane`, `withLane` y el `lane` de una
  máscara lo hacen con un índice que no es un carril.
- `min` y `max` de floats dan NaN cuando cualquiera de los carriles lo es, y
  toman `-0.0` por menor que `+0.0`, en cada procesador. `sqrt` de un carril
  negativo es NaN. `abs` del menor entero da él mismo. `saturatingAdd` y
  `saturatingSub` se quedan en el menor o el mayor valor del tipo.
- Una comparación con un carril NaN es `false`, y `notEqual` es `true`.
  `choose` da en cada carril el de `whenTrue` donde la máscara es `true` y el
  de `whenFalse` donde no; no se llama `select`, que es palabra reservada.
  `bits` tiene el bit `i` puesto cuando el carril `i` es `true`.
- `sum`, `minLane` y `maxLane` combinan por mitades: el carril `j` con el
  carril `j + lanes / 2`, hasta que queda uno. Los enteros se envuelven. El
  resultado de `sum` con floats depende así del ancho, por cómo agrupa.
- `swizzle` da en cada carril el byte de `self` en el índice que `indexes`
  tiene ahí, y cero para un índice de 16 o más; existe también en
  `Vector128[UInt8]` y `Vector128[Int8]`, con índices de su tipo.
- `lower` tiene los carriles desde el 0 y `upper` el resto; `joined` los une.
- `to[U]` convierte el valor de cada carril a un `U` del mismo ancho: entre
  `Int32`, `UInt32` y `Float32`, y entre `Int`, `UInt` y `Float`. Un float pasa
  al entero más cercano hacia cero, al mayor o al menor cuando no cabe, y a
  cero si es NaN; un entero que no cabe, al mayor o al menor. `cast[U]` lee los
  mismos bits como carriles de cualquier `U`. Otro `U` en `to` es un error que
  nombra los que hay y `cast`.

### 14.47 `std.cpu.x64` y `std.cpu.arm64`

Cada función de estos módulos es una instrucción del procesador, o las pocas
que hacen una operación, y su documentación dice qué variante de
`cpu.Feature` necesita. `std.cpu.x64` es de x64 y `std.cpu.arm64` de arm64
(6.8 del lenguaje): importar uno desde un archivo que también es de la otra
arquitectura es `E1008`, cuyo mensaje dice que se importe desde un archivo de
la suya, como `name_x64.to`, o que se limite el paquete con
`architectures = ["x64"]`.

~~~tondo pseudocode
// std.cpu.x64
pub fn crc32cByte(crc: UInt32, value: Byte): UInt32           // Sse42, que el baseline tiene
pub fn crc32cInt(crc: UInt32, value: UInt): UInt32            // Sse42
pub fn depositBits(value: UInt, mask: UInt): UInt             // Bmi2
pub fn extractBits(value: UInt, mask: UInt): UInt             // Bmi2
pub fn aesEncrypt(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]      // Aes
pub fn aesEncryptLast(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]  // Aes
pub fn aesDecrypt(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]      // Aes
pub fn aesDecryptLast(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]  // Aes
pub fn carrylessMultiply(a: simd.Vector128[UInt], b: simd.Vector128[UInt], halves: Int): simd.Vector128[UInt]  // Pclmulqdq
pub fn pause()                                                // ninguna

// std.cpu.arm64
pub fn crc32cByte(crc: UInt32, value: Byte): UInt32           // Crc32
pub fn crc32cInt(crc: UInt32, value: UInt): UInt32            // Crc32
pub fn aesEncrypt(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]  // Aes
pub fn aesDecrypt(state: simd.Vector128[Byte], key: simd.Vector128[Byte]): simd.Vector128[Byte]  // Aes
pub fn aesMixColumns(state: simd.Vector128[Byte]): simd.Vector128[Byte]          // Aes
pub fn aesInverseMixColumns(state: simd.Vector128[Byte]): simd.Vector128[Byte]   // Aes
pub fn polynomialMultiply(a: UInt, b: UInt): simd.Vector128[UInt]                // Pmull
pub fn pause()                                                // ninguna
~~~

- En x64 son, en orden, `crc32` sobre un byte y sobre 64 bits, `pdep`,
  `pext`, `aesenc`, `aesenclast`, `aesdec`, `aesdeclast`, `pclmulqdq` y
  `pause`; en arm64, `crc32cb`, `crc32cx`, `aese`, `aesd`, `aesmc`, `aesimc`,
  `pmull` de 64 bits e `isb`. El CRC es el CRC-32C, de Castagnoli, sin
  invertir antes ni después; los 64 bits entran del byte más bajo al más
  alto. El estado de AES tiene en el byte `r + 4c` la fila `r` de la columna
  `c`, como FIPS 197 lo pone en memoria.
- `halves` de `carrylessMultiply` es una constante escrita en la llamada, que
  la instrucción lleva dentro: 0 multiplica las mitades bajas de los dos, 1 la
  alta de `a` y la baja de `b`, 16 la baja de `a` y la alta de `b`, y 17 las
  altas. Otro valor, o uno que no se conoce al compilar, es `E1901`, cuyo
  mensaje da los cuatro y lo que toma cada uno.
- Una llamada es la instrucción, en el sitio donde se escribe, y hace que la
  función que la contiene necesite la característica, salvo que el nivel del
  build la tenga (7.8 del toolchain).
- Lo que tienen las dos arquitecturas se ofrece una vez, desde el módulo al
  que pertenece y escrito con estas por dentro, como un `hash.crc32c(bytes)`:
  cada una de esas funciones es un cambio aparte.

### 14.48 `std.plugin`

Un plugin es una implementación de un trait que el programa carga mientras
corre: de una librería compartida, en el mismo proceso, o de un programa
propio, por su entrada y su salida estándar. Lo que cruza son datos escritos
en MessagePack, y el contrato se comprueba al cargar el plugin.

~~~tondo pseudocode
pub annotation Contract = {}
pub annotation Export = {}

pub enum Error {
    NotLoaded(String)   // la librería o el programa no se cargó o no arrancó, con por qué
    Contract(String)    // el plugin se hizo con otro contrato, con qué difiere
    Panicked(String)    // el plugin entró en pánico en una llamada, con su mensaje
    Format(String)      // lo que cruzó no se pudo leer, con por qué
    Closed              // el plugin ya no está: su programa terminó
}
impl Display for Error
impl serialization.Encode for Error
impl serialization.Decode for Error
~~~

#### El contrato

- Un contrato es un trait con `@plugin.Contract` delante (27.13 del
  lenguaje). Cada método toma `self`, no `mut self` ni `var self`, no tiene
  parámetros de tipo y da `T ! plugin.Error` o `T ! (E | plugin.Error)`; los
  tipos de sus parámetros, `T` y `E` implementan `serialization.Encode` y
  `serialization.Decode`. El trait no tiene parámetros de tipo ni requiere
  otro trait. Cada incumplimiento es `E1119` en el método o el trait, y dice
  cuál es.
- En el módulo de un contrato `Name`, el compilador declara, como declara el
  cliente de un servicio de un `.proto`:

  ~~~tondo pseudocode
  pub type NamePlugin
  impl Name for NamePlugin
  pub fn NamePlugin.load(path: String): NamePlugin ! plugin.Error
  pub fn NamePlugin.start(command: Command): NamePlugin ! plugin.Error
  pub fn NamePlugin.contract(): plugin.Description
  pub fn NamePlugin.answer[T: Name](implementation: T, method: Int, given: Array[Byte]): (Int, Array[Byte])
  pub fn serveName[T: Name + Send + Share](implementation: T): !plugin.Error
  ~~~

  `load` carga el plugin de una librería, `start` arranca un programa y habla
  con el plugin que sirve, y `serveName` sirve `implementation` al programa
  que arrancó este, hasta que ese programa cierra su lado. `contract` y
  `answer` son lo que usan `serveName` y las entradas de una librería.
- Un `NamePlugin` es un handle, `Send` y `Share`, cuyos métodos se pueden
  llamar desde varias tareas a la vez: cada llamada escribe sus argumentos,
  hace la llamada y lee el resultado o el error. Cuando se va su última
  copia, se va el plugin: un programa recibe el fin de su entrada y se le
  espera, como a un `Process` (14.13); una librería termina su runtime y se
  descarga (19.3).

#### Un plugin

- **Como librería.** Un proyecto construido con `tondo build --library`
  ofrece un contrato con una función marcada `@plugin.Export`, sin
  parámetros, que da `impl Name` de un tipo `Send` y `Share`. Se la llama una
  vez, al cargar la librería, y su valor vive mientras la librería. Una
  segunda función así, una con parámetros o una que no da un `impl` es
  `E1119`, que dice la forma que se escribe.
- **Como programa.** Un programa cuyo `main` llama `serveName(value)` es un
  plugin con el que habla `NamePlugin.start`. La misma implementación sirve de
  las dos maneras.

#### Lo que cruza

- Los bytes de una llamada son MessagePack de una lista de los argumentos del
  método, en su orden; los de un resultado, del valor, `nil` cuando no hay
  valor; los de un fallo, del error.
- La huella de un contrato es el SHA-256 en hexadecimal de este texto: una
  línea `contract <módulo>.<Name>`; una línea por método, en el orden en que
  se declaran, `fn <nombre>(<tipos de los parámetros>): <tipo del resultado>`;
  y una línea por cada record, enum o newtype que esos tipos alcanzan, en el
  orden en que aparecen, `type <nombre> = { <campo>: <tipo>, ... }`,
  `type <nombre> = enum { <Variante>, <Variante>(<tipos>), <Variante> { ... } }`
  o `type <nombre> = (<tipo>)`. Cada tipo se escribe con el nombre con que
  lo muestran los diagnósticos. Dos contratos con una huella son el mismo
  para un plugin; cualquier otra diferencia es otro contrato.
- Una librería con una función `@plugin.Export` publica, con las convenciones
  de C, nombres que esta sección fija para que un plugin se pueda escribir
  en otro lenguaje:

  ~~~c
  /* El contrato: MessagePack de [módulo y nombre, huella, nombres de los métodos]. */
  void tondo_plugin_contract(const uint8_t **bytes, size_t *length);

  /* Llama al método número `method`, contado desde 0 en el orden del trait.
   * Da 0 y el resultado, 1 y el error propio del método, o 2 y un
   * plugin.Error. `*output` se libera con tondo_plugin_free. */
  int32_t tondo_plugin_call(uint32_t method, const uint8_t *input, size_t input_length,
                            uint8_t **output, size_t *output_length);

  void tondo_plugin_free(uint8_t *bytes, size_t length);
  ~~~

- Cargar una librería la abre (19.3), lee su contrato y compara la huella.
  Si difieren, o falta una entrada, es `plugin.Error.Contract`, con los
  nombres de los dos contratos. Su función `@plugin.Export` se llama al leer
  el contrato, una vez. Si entra en pánico, la entrada de la librería lo
  detiene con `recover`. En vez de la lista del contrato devuelve el registro
  MessagePack `{"kind": "NotLoaded", "detail": mensaje}`, con el mensaje del
  pánico como texto. El cargador copia el mensaje, libera ese registro con
  `tondo_plugin_free` y devuelve `plugin.Error.NotLoaded(mensaje)`. No libera
  con esa función la lista del contrato. Una respuesta mal formada sigue
  dando `plugin.Error.Format`.
- Un programa habla en tramas por su entrada y su salida estándar: una
  longitud de cuatro bytes, el más significativo primero, y tantos bytes de
  MessagePack. La primera trama del plugin es su contrato, como arriba. Una
  petición es `[id, method, arguments]`, con los argumentos como una lista
  de MessagePack, y su respuesta `[id, status, payload]`, con el `status` de
  arriba y el valor del `payload` dentro. Las respuestas pueden llegar en
  cualquier orden; `id` las empareja. Lo que el plugin escribe en su salida de
  errores va donde va la del programa.
- Un pánico en un método se detiene en la llamada con `recover` y vuelve como
  `plugin.Error.Panicked`, en una librería y en un programa. Un programa que
  termina deja cada llamada que espera con `plugin.Error.Closed`.
- Una tarea que se cancela mientras espera a un plugin deja de esperar. En una
  librería, la llamada sigue hasta su fin y su resultado se descarta; en un
  programa, su respuesta se descarta cuando llega.
- Fuera de este alcance quedan las llamadas del plugin al programa que lo
  cargó, los métodos que dan o toman un canal o un stream, un plazo que viaje
  con una llamada, un plugin cargado en el proceso con un muro alrededor, y
  los contratos que cambian y siguen siendo compatibles.

## 15. Contrato exigido a cada módulo

Antes de considerarse especificado, cada módulo debe incluir:

### 15.1 Identidad

- Nombre canónico.
- Versión desde la que existe.
- Edición mínima y máxima, si existe.
- Clase de disponibilidad.
- Targets, perfiles y capabilities.
- Dependencias estándar directas.

### 15.2 Declaraciones

- Firmas Tondo exactas.
- Visibilidad.
- Tipos nominales y constructibilidad.
- Variantes y payloads de enums.
- Constraints.
- Capacidades estructurales.
- Métodos inherentes y traits.
- Operaciones terminales.

### 15.3 Semántica

- Precondiciones.
- Resultado normal.
- Ausencia.
- Errores y su prioridad.
- Pánicos cerrados.
- Orden de evaluación.
- Orden de output o iteración.
- Mutación, copia, movimiento y préstamos.
- Efectos de host.

### 15.4 Ejecución

- Si espera y en qué puntos.
- Puntos de cancelación.
- Backpressure.
- Cleanup normal y anormal.
- Atomicidad y datos parciales.
- Seguridad de retry.

### 15.5 Coste

- Complejidad.
- Allocation y COW.
- Materialización.
- Límites.
- Resolución o precisión.
- Comportamiento ante overflow y agotamiento.
- Ruta escalar de referencia y rutas optimizadas, cuando existan.
- Workloads, métricas y umbrales de regresión.
- Efecto sobre tamaño de código y tiempo de compilación.

### 15.6 Portabilidad

- Comportamiento común.
- Diferencias declaradas por target.
- Datos nativos no portables.
- Encoding.
- Reproducibilidad.

### 15.7 Evidencia

- Ejemplos verificables por `tondo doc-test`: parse, formato y typecheck cuando
  corresponda, sin ejecución ni efectos.
- Para cualquier comportamiento runtime mostrado, un caso de aceptación
  enlazado que ejecute la API pública mediante `tondo test` o conformidad.
- Casos positivos.
- Rechazos estáticos.
- Fallos recuperables.
- Límites.
- Composición.
- Properties o modelo.
- Adaptador público de conformidad.
- Benchmarks reproducibles cuando la API esté en un hot path.
- Expansión y hashes de providers/generators cuando genere código.

Una sección marcada “implementation-defined” debe enumerar exactamente qué
puede variar y cómo puede observarse. No es una cláusula abierta.

---

## 16. Testing y conformidad

### 16.1 Corpus por API

Cada API pública tiene evidencia en seis dimensiones:

1. Camino positivo.
2. Rechazo o fallo.
3. Límite.
4. Composición.
5. Oracle independiente o modelo.
6. Frontera pública.

Una única prueba puede cubrir varias dimensiones solo cuando la matriz enlaza
la observación exacta; proximidad de código no cuenta como evidencia.

El coordinador de conformance debe tener una fila por cada fila normativa de la
matriz y no puede inferir una observación desde la mera existencia de un
directorio, un kernel o un test vecino. Cada estado `partial`, `pending` o
`gap` lleva razón y referencias; solo `verified` puede entrar en una promoción,
y únicamente cuando el adaptador público haya producido la observación
correspondiente. `testing/stdlib-conformance-coordination.json` y su checker
son la fuente ejecutable de esta clausura administrativa.

La documentación mantiene la misma disciplina: un ejemplo debe ser
reproducible desde un comando registrado y, si es un fixture runtime, conservar
sus sidecars de salida y estado. La existencia de una implementación Rust o de
un documento no convierte por sí sola una firma en API completa; el estado
`public_api` se deriva de `testing/stdlib-public-api.json` y no se puede
promover desde la documentación.

### 16.2 Tests adicionales por clase

Una API core prueba además:

- Determinismo.
- Ownership.
- COW o independencia de writes cuando aplique.
- Valores vacíos y máximos representables.

Una API capability-gated prueba además:

- Import y uso con capability presente.
- Rechazo `E1008` con capability ausente.
- Fallos del host.
- Cleanup.
- Matriz de targets publicada.

Una API que espera prueba además:

- Suspensión real.
- Progreso de otras tasks.
- Cancelación.
- Pánico y error durante cleanup.
- Roots a través de fronteras de suspensión implícitas o explícitas.
- Backpressure y límites.

Un codec o parser prueba además:

- Vectores oficiales e interoperabilidad con al menos dos implementaciones
  independientes cuando existan.
- Fuzzing de parser, decoder, streaming y round trip.
- Chunks en todos los boundaries relevantes.
- Profundidad, longitud, overflow y payloads truncados o mal formados.
- Policies de unknown/duplicate fields.
- Equivalencia typed/dynamic cuando representen el mismo valor.
- Equivalencia byte a byte entre oracle escalar y cada kernel optimizado.
- Ausencia de materialización intermedia en la ruta tipada mediante
  instrumentación de allocations.

Un provider o generador prueba además:

- Determinismo byte a byte.
- Sandbox y denegación de todas las capabilities.
- Presupuestos de pasos, memoria y output.
- Spans y diagnostics de input.
- Colisiones, outputs ausentes/adicionales y fuente generada inválida.
- Expansiones genéricas, campos privados autorizados y conflictos de coherencia.

Un recurso afín prueba además:

- Consumo correcto.
- Doble consumo rechazado.
- Abandono rechazado.
- Unwind.
- Fallback defensivo del host.

### 16.3 Conformidad pública

La suite estándar:

- Es independiente de la implementación.
- Tiene versión y manifest propios.
- Fija la especificación y distribución por hash.
- Se ejecuta mediante un adaptador público.
- Regenera el corpus Tondo 0.1 contra el contrato actual.
- Ejecuta el mismo corpus contra VM y futuro backend nativo.
- Distingue limitación de target de fallo de implementación.

Un target solo anuncia un módulo cuando supera todos sus casos aplicables.

### 16.4 Dogfooding

Cuando `tondo test` exista:

- Las partes portables de stdlib se prueban mediante el runner público.
- Los helpers de `std.testing` se prueban a sí mismos sin registro privado.
- Los ejemplos del spec se ejecutan.
- Los tests privilegiados permanecen separados y justifican su frontera.

No se crea un segundo harness exclusivo para la stdlib.

El diagnóstico dinámico sigue la frontera de
[`docs/contracts/diagnostic-tooling.md`](./docs/contracts/diagnostic-tooling.md):
race detection, retención/leaks y crash dumps pertenecen al compilador, runtime
y CLI. `std.testing` solo conserva el contexto de test, logs, tags y artifacts
que el runner ya define; el catálogo STD-0.1 no añade `std.race`, `std.leaks` ni
`std.crash`, ni duplica APIs sync/async para instrumentarlas. Los hooks internos
que necesite la VM o el backend nativo no forman parte de la superficie pública.
La VM hosted ya implementa la capa interna de observabilidad de
`DIAG-RUNTIME-001`, documentada en
[`docs/contracts/diagnostic-runtime.md`](./docs/contracts/diagnostic-runtime.md);
los adapters de los owners B se incorporan posteriormente en
`DIAG-STDLIB-001`.

---

## 17. Evolución de la API

### 17.1 API estable únicamente

El namespace `std` publicado no contiene APIs experimentales. Una propuesta
todavía inestable vive:

- En una rama de especificación.
- En un paquete ordinario fuera de `std`.
- En un prototipo interno no accesible desde fuente.

No existe `std.experimental`, flag oculto ni variable de entorno que cambie la
API publicada.

### 17.2 Cambios aditivos

Antes de aceptar una adición se comprueba:

- Que pertenece al catálogo o lo actualiza deliberadamente.
- Que no duplica otra forma.
- Que no cambia resolución.
- Que su propietario canónico es claro.
- Que sus capabilities son mínimas.
- Que puede documentarse y probarse por completo.
- Que no obliga a congelar una ABI o layout.

### 17.3 Deprecación

STD-0.1 no introduce sintaxis de deprecación. Una API publicada permanece hasta
una versión mayor. La documentación puede recomendar una alternativa, pero el
toolchain no inventa annotations o warnings sin una especificación separada.

### 17.4 Correcciones

Corregir una divergencia entre implementación y spec restaura el contrato. La
release note identifica:

- Comportamiento incorrecto anterior.
- Comportamiento normativo.
- Versiones y targets afectados.
- Tests que evitan regresión.

Si programas válidos dependían razonablemente del comportamiento documentado,
el cambio se trata como compatibilidad, no como bug conveniente.

---

## 18. Características deliberadamente diferidas

No forman parte de STD-0.1:

- Locale y formatting cultural implícito; calendario civil y zonas horarias sí
  pertenecen a `std.time`.
- gRPC-Web, Connect y la compresión de los mensajes de gRPC; Protobuf y gRPC
  sobre HTTP/2 sí pertenecen a STD-0.1.
- Formatos adicionales a JSON, MessagePack, Protobuf, YAML, TOML y CBOR.
- Aleatoriedad y entropía de usuario.
- Streams generales o reactivos; los protocolos acotados de byte I/O de
  `std.io`, sockets de `std.net` y los canales del lenguaje sí pertenecen a
  0.1.
- Priority queues.
- Decimal, BigInt y Complex.
- Matrices, tensors y álgebra lineal.
- `Cell` y mutabilidad interior general; `WeakRef[T]` pertenece al prelude
  de la edición (26.3 del lenguaje).
- Dynamic linking y plugins.
- Package manager y acceso a registries.

La presencia de la capability correspondiente en
`tondo-capabilities-draft` no adelanta estas APIs.

La división siguiente es solo una secuencia de implementación; ambas fases
pertenecen al mismo contrato y deben cerrarse antes de publicar 0.1.0:

~~~text
STD-0.1A foundation + hosted
    -> backend nativo conforme
        -> STD-0.1B concurrency + application
            -> Gate S1 y publicación STD 0.1.0
~~~

Una necesidad concreta puede promover una familia mediante una revisión del
tracker y de esta especificación, no mediante implementación ad hoc.

---

## 19. Integración del borrador actual

Tondo todavía no tiene una release. La stdlib, el adaptador hosted y el corpus
de conformidad forman una única línea viva y usan el contrato canónico descrito
aquí. Un cambio actualiza en el mismo bloque PackageId, interfaces, lowering,
runtime, tests y manifest; no se conserva un paquete bootstrap, un shim o una
suite anterior por compatibilidad.

### 19.1 `std.console`

`std.console` escribe en la salida y la salida de error del programa y lee su
entrada:

~~~tondo
console.println("hello")
console.eprintln("warning: no config, using defaults")
match console.readLine() {
    some(line) => console.println("read {line}"),
    none => console.println("no more input"),
}
~~~

La superficie es:

~~~tondo pseudocode
pub fn print(text: String)
pub fn println(text: String)
pub fn eprint(text: String)
pub fn eprintln(text: String)
pub fn readLine(): String?
pub fn flush(): Unit ! io.IoError

pub fn stdout(): io.Writer
pub fn stderr(): io.Writer
pub fn stdin(): io.Reader
pub fn setOutput(writer: io.Writer)
pub fn setError(writer: io.Writer)
pub fn setInput(reader: io.Reader)
~~~

- `print` y `println` escriben en la salida actual; `eprint` y `eprintln`, en
  la salida de error. `println` y `eprintln` añaden un único LF. No esperan al
  sistema operativo ni pueden fallar: una llamada es una sentencia ordinaria.
- `readLine` lee la siguiente línea de la entrada actual sin su `\n` ni `\r\n`,
  o `none` al final. Los bytes que no son UTF-8 se sustituyen por `U+FFFD`; un
  fallo del host cuenta como final de la entrada. Mientras espera la entrada
  del programa no ocupa un thread; si la tarea se cancela, deja de esperar al
  instante y lo que llegue queda para la siguiente lectura.
- `stdout()`, `stderr()` y `stdin()` devuelven los streams actuales como
  `io.Writer` e `io.Reader`. `setOutput`, `setError` y `setInput` los
  reemplazan para todo el programa, todas sus tareas incluidas; lo que el
  stream anterior tenga pendiente le llega antes:

~~~tondo
let buffer = io.Buffer()
let previous = console.stdout()
console.setOutput(buffer.writer())
report()
console.setOutput(previous)
let captured = buffer.text()?
~~~

- La salida estándar se acumula en un buffer que el runtime entrega cuando se
  llena, en cada línea si es una terminal o el programa es un build de
  depuración o vivo, cuando el programa se queda sin nada que hacer, antes de
  leer la entrada, al terminar el programa y antes de que una tarea se pare en
  un breakpoint, en cuanto la salida lo admita sin esperar (no en una
  ejecución que se graba o se reproduce); un programa nunca necesita llamar a
  `flush`. La salida
  de error no se acumula. `flush` entrega lo pendiente de la salida actual y
  devuelve el primer fallo de entrega ocurrido desde el anterior `flush`.
- Un fallo de entrega que el programa no observe se reporta al terminar en
  stderr como `error: standard output: …` y el proceso termina con estado 1,
  salvo que ya termine con otro estado de error o pánico. Lo que una tarea no
  llegó a escribir porque una cancelación o un plazo cortó su espera (11.15 y
  11.17 del lenguaje) no es un fallo de entrega. Escribir en una pipe cuyo
  lector ya cerró termina el proceso sin mensaje, como cualquier herramienta del
  sistema; en un programa que ya usó la red (14.24), esa escritura falla con
  `Closed` en vez de terminarlo.

### 19.2 `std.process`

`std.process` lanza procesos. `Command` y `Pipeline` son planes inertes del
lenguaje (20.5 y 20.6 de su especificación): describirlos no ejecuta nada, se
componen con `|` y son `Copy`, `Send` y `Share`.

~~~tondo
import std.process

let log = process.command("git", "log", "--oneline")
let output = (log | process.command("grep", pattern)).output()?
console.print(output.text()?)

process.command("make", "all")
    .directory("build")
    .env("CC", "clang")
    .stdout(process.Output.Append("build.log"))
    .stderr(process.Output.Stdout)
    .check()?
~~~

La superficie es:

~~~tondo pseudocode
pub fn command(program: String, arguments: ...String): Command
pub fn shell(text: String): Command
pub fn exit(code: Int): Never

pub enum Input {
    Inherit
    Null
    Text(String)
    Bytes(Array[Byte])
    File(String)
    Reader(io.Reader)
    Pipe
}
pub enum Output {
    Inherit
    Null
    Capture
    File(String)
    Append(String)
    Writer(io.Writer)
    Stdout
    Pipe
}
pub type ExitStatus = { code: Int, success: Bool }
pub type ProcessOutput = {
    stdout: Array[Byte]
    stderr: Array[Byte]
    combined: Array[Byte]
    statuses: Array[ExitStatus]
}
pub enum ProcessError {
    NotFound
    PermissionDenied
    InvalidData
    Failed(ExitStatus, ProcessOutput)
    Host
    InvalidCommand(String)
}
pub type Process

pub fn Command.directory(self, path: String): Command
pub fn Command.env(self, name: String, value: String): Command
pub fn Command.removeEnv(self, name: String): Command
pub fn Command.clearEnv(self): Command
pub fn Command.stdin(self, input: Input): Command
pub fn Command.stdout(self, output: Output): Command
pub fn Command.stderr(self, output: Output): Command
pub fn Command.mergeStderr(self): Command
pub fn Command.group(self): Command
pub fn Command.grace(self, grace: time.Duration): Command
pub fn Command.invokedAs(self, name: String): Command
pub fn Command.exec(self): Never ! ProcessError
pub fn Pipeline.stdin(self, input: Input): Pipeline
pub fn Pipeline.stdout(self, output: Output): Pipeline
pub fn Pipeline.mergeStderr(self): Pipeline
pub fn Pipeline.group(self): Pipeline
pub fn Pipeline.grace(self, grace: time.Duration): Pipeline

// En Command y en Pipeline:
pub fn run(self): Unit ! ProcessError
pub fn status(self): ExitStatus ! ProcessError
pub fn output(self): ProcessOutput ! ProcessError
pub fn check(self): ProcessOutput ! ProcessError
pub fn text(self): String ! ProcessError
pub fn lines(self): Array[String] ! ProcessError
pub fn start(self): Process ! ProcessError

pub fn ProcessOutput.text(self): String ! ProcessError
pub fn Process.stdin(self): io.Writer
pub fn Process.stdout(self): io.Reader
pub fn Process.stderr(self): io.Reader
pub fn Process.id(self): Int
pub fn Process.wait(self): ExitStatus ! ProcessError
pub fn Process.output(self): ProcessOutput ! ProcessError
pub fn Process.check(self): ProcessOutput ! ProcessError
pub fn Process.cancel(self): ExitStatus ! ProcessError
pub fn Process.detach(self)
pub fn Process.signal(self, signal: Signal)

pub enum Signal { Interrupt, Terminate, Hangup, User1, User2, Quit, Kill }
pub fn signals(wanted: ...Signal): Receiver[Signal]
pub fn signal(pid: Int, sent: Signal): Unit ! ProcessError
pub fn which(name: String): String?
pub fn parse(text: String): Pipeline ! ProcessError
pub fn splitWords(text: String): Array[String]?
pub fn quoted(words: Array[String]): String
~~~

Planes:

- `command` guarda el programa y cada argumento por separado: no hay shell,
  globbing ni expansión de variables. `shell` es el único constructor que usa
  el shell del sistema (`/bin/sh -c` en Unix).
- `parse` lee una línea que llega mientras el programa corre como `$( )` lee
  su texto (20.5 del lenguaje), pero `{` y `}` son caracteres sin más. Da
  siempre un `Pipeline`, de una etapa cuando hay una. Lo que rechaza el
  literal es `ProcessError.InvalidCommand`, con el porqué.
- `|` une el stdout de la última etapa de la izquierda con el stdin de la
  primera de la derecha mediante una pipe del sistema, que aplica
  backpressure. `mergeStderr()` envía además el stderr al mismo sitio que el
  stdout (`|&`, `2>&1`); en un `Pipeline`, el de todas sus etapas.
- `directory`, `env`, `removeEnv` y `clearEnv` fijan el directorio y el
  entorno del hijo, que por lo demás hereda los del programa (14.3.6).
- `stdin`, `stdout` y `stderr` redirigen los streams: `Inherit` usa los del
  programa, `Null` ninguno, `Text` y `Bytes` dan una entrada fija, `File` lee o
  escribe un archivo (`<`, `>`), `Append` añade al final (`>>`), `Reader` y
  `Writer` conectan un stream de `std.io` —como un `io.Buffer` o la consola—,
  `Capture` recoge la salida en el `ProcessOutput`, `Stdout` envía el stderr
  al stdout (`2>&1`) y `Pipe` deja el stream al programa a través del
  `Process`. En un `Pipeline`, `stdin` es la de la primera etapa y `stdout` la
  de la última.

Ejecución:

- `run` usa por defecto los streams del programa, espera, y falla con
  `ProcessError.Failed` cuando una etapa no termina con éxito, con el estado
  de cada etapa dentro y nada capturado. Un programa que quiere el código de
  un comando que corre con sus streams compara ese error.
- `status` espera sin entrada y descartando la salida.
- `output` captura stdout y stderr, sin entrada, y devuelve un
  `ProcessOutput`. `check` hace lo mismo y devuelve `ProcessError.Failed` con
  el estado y la salida si alguna etapa no termina con éxito.
- `text` es `check`, y después su stdout como UTF-8 (`InvalidData` si no lo
  es) sin los saltos de línea del final; `lines`, ese texto por líneas, y
  ninguna sin salida.
- `start` inicia el proceso sin esperarlo; sus streams son los del programa
  salvo los redirigidos. `Process.wait`, `output`, `check` y `cancel` lo
  esperan, a sus etapas y a que se cierren sus tuberías; `cancel` termina
  antes todas sus etapas.
- Las redirecciones explícitas prevalecen sobre los valores por defecto de
  cada operación.
- Un código de salida distinto de cero es un dato: solo `check` lo convierte en
  error. El estado de un `Pipeline` tiene éxito cuando lo tienen todas sus
  etapas (`pipefail`), y su código es el de la última etapa que falla, o el de
  la última. Un proceso terminado por una señal tiene el código `128 + señal`,
  como lo informan los shells.
- `combined` reúne stdout y stderr en el orden en que el host los entregó, sin
  inventar un orden por líneas. Los stderr de un `Pipeline` se concatenan en
  orden de etapas.
- `ProcessOutput.text()` decodifica el stdout como UTF-8 y devuelve
  `InvalidData` si no lo es.
- No poder iniciar un programa da `NotFound` o `PermissionDenied`; `Host`
  reúne los demás fallos del host.

Vida de un `Process` (20.9 del lenguaje):

- Abandonar el handle cierra la entrada de sus procesos y espera a que
  terminen, como un `Join`; durante un pánico, o en una tarea cancelada o
  cuyo plazo venció, los termina y espera a sus etapas, no a sus tuberías.
  `detach()` los suelta para que sigan sin esperarlos, también después de
  terminar el programa.
- Cancelar la tarea que espera un proceso, o el plazo de un `within` o la
  alarma de un `recover` que acaba su espera, termina sus etapas y espera a
  que acaben: la llamada no da nada (11.15 del lenguaje) y no deja zombies.
  No espera a que se cierren sus tuberías, que puede retener lo que ellas
  lanzaron: eso sigue, salvo con `group()`.
- `exit(code)` entrega la salida pendiente de la consola y la de los archivos
  abiertos (10.5), y termina el programa con ese código, sin ejecutar los
  `defer` ni esperar a otras tareas. Mata los procesos hijos que siguen
  corriendo y no se soltaron con `detach()`, sin el margen de su `grace`.

Señales:

- `Interrupt` (Ctrl-C) y `Terminate` (`kill`, `docker stop`, Kubernetes)
  cancelan el programa sin que escriba nada (20.10 del lenguaje): sus
  tareas ejecutan sus `defer` y termina con `130` o `143`. Un servidor de
  `App.listen` drena antes sus conexiones (14.24). Un `defer` que necesita esperar, como para enviar lo que le queda,
  lo hace dentro de un `within`, que le da hasta su plazo (11.15 y 11.17 del
  lenguaje).
- `signals(...)` entrega en un canal las señales pedidas que llegan, en vez de
  su efecto: ya no cancelan ni terminan el programa, que decide qué hacer,
  como recargar su configuración con `Hangup`. Las que el canal no ha leído
  se juntan: dos iguales seguidas son una. Cuando el programa suelta el
  `Receiver`, las señales que solo él recibía vuelven a su efecto.
- `Process.signal` envía una señal a los procesos de un hijo; `cancel` sigue
  siendo la forma de terminarlo y esperarlo. `signal(pid, sent)` la envía a
  un proceso que el programa no arrancó: `NotFound` si no existe y
  `PermissionDenied` si el programa no puede enviársela. `Quit` es Ctrl-\
  y `Kill` termina un proceso sin dejarle responder, así que nunca se recibe:
  `signals` la ignora.
- `group()` arranca el comando, o cada etapa de una pipeline, en un grupo de
  procesos propio, del que la primera etapa es líder: `cancel` y `signal`
  llegan al grupo entero, también a lo que lanzaron sus procesos, como los
  binarios de test que lanza `go test`. Sin `group()` llegan solo a las
  etapas, y lo que lanzaron sigue. Lo mismo hace el plazo o la cancelación
  que acaba la espera de una llamada: con `group()` termina el grupo
  entero, y así es como un programa termina lo que dejan sus procesos. El
  Ctrl-C de la terminal llega entonces solo al programa, que decide con
  `signals`, así que un programa interactivo arranca sin `group()`.
- `grace(time)` da un margen para terminar: `cancel()`, y la cancelación de la
  tarea que espera al proceso, envían `Terminate` y solo pasado el margen
  `Kill` a lo que sigue, como `docker stop`; sin él, `Kill` al instante.
  Cuando el proceso termina, la salida que captura y que algún descendiente
  mantiene abierta se espera también como mucho ese margen.
- `invokedAs(name)` da al programa del comando ese `argv[0]` en lugar de su
  path, como lo ve `env.invokedAs()`.
- `exec()` hace del programa el del comando, con su entorno, su directorio y
  las redirecciones que no lo necesitan, a archivos o a nada: el programa no
  sigue. Solo vuelve si no puede, con su `ProcessError`; una tubería o una
  captura, que nadie leería, es `InvalidData`. Antes entrega la salida
  pendiente de la consola.
- `which(name)` da el archivo que un shell ejecutaría para `name`: el propio
  `name` si tiene un `/`, o el primero con ese nombre, que se pueda ejecutar,
  en los directorios de `PATH`; `none` si no hay ninguno.
- `splitWords(text)` parte una línea de comandos como un shell POSIX, con sus
  comillas simples y dobles y sus barras, sin expandir nada: ni variables ni
  patrones. `go test -run 'A B'` da `["go", "test", "-run", "A B"]`; una
  comilla sin cerrar, o una barra al final, da `none`. `quoted(words)` escribe
  palabras en una línea que un shell parte otra vez en ellas: cada una que
  tiene algo más que letras y dígitos ASCII y `_@%+=:,./-` va entre comillas
  simples.

### 19.3 `std.ffi`

`std.ffi` acompaña a las declaraciones `extern fn` y `extern type` (16.16 del
lenguaje): nombra los tipos de C y da memoria y strings que C puede usar.

~~~tondo
import std.ffi

extern fn strlen(text: ffi.CString): ffi.CSize

let length = unsafe { strlen("tondo") }       // 5
let buffer = ffi.allocate[ffi.CChar](64)
unsafe { ffi.free(buffer) }
~~~

Tipos de C, alias de los tipos de Tondo del mismo tamaño y signo en los targets
soportados:

| Alias | Tipo | Alias | Tipo |
|---|---|---|---|
| `CChar` | `Byte` | `CULong` | `UInt64` |
| `CShort` | `Int16` | `CLongLong` | `Int` |
| `CUShort` | `UInt16` | `CULongLong` | `UInt64` |
| `CInt` | `Int32` | `CSize` | `UInt64` |
| `CUInt` | `UInt32` | `CSSize` | `Int` |
| `CLong` | `Int` | `CFloat` | `Float32` |
| `CDouble` | `Float` | `CBool` | `Bool` |

- `CString` es un `char*` que termina en un byte cero: un newtype de
  `Pointer[CChar]`, que se usa como él y al revés. Un `String` pasa donde una
  función de C toma un `CString` como una copia para la llamada.
- `Void` es lo que señala `void*`: un tipo opaco, y todo `Pointer[T]` o
  `CString` se usa como `Pointer[Void]`.
- `VaList` es el `va_list` de C, opaco: una función que C llama lo recibe como
  `Pointer[VaList]` y lo pasa a la función de C que lo formatea.

Funciones:

~~~tondo pseudocode
pub fn sizeOf[T](): Int
pub fn alignOf[T](): Int
pub fn allocate[T: ~Copy](count: Int = 1): Pointer[T]
pub unsafe fn free(pointer: Pointer[Void]?)
pub unsafe fn copy[T](from: Pointer[T], to: Pointer[T], count: Int = 1)
pub fn toCString(text: String): CString
pub unsafe fn fromCString(text: CString): String
pub fn toCChars(text: String, count: Int): Array[CChar]
pub fn fromCChars(chars: Array[CChar]): String
pub unsafe fn writeCString(text: String, to: Pointer[CChar], capacity: Int): Int
pub unsafe fn bytes(from: Pointer[Byte], count: Int): Array[Byte]
pub fn context[T: ~Copy](value: T): Pointer[Void]
pub unsafe fn fromContext[T](data: Pointer[Void]): T
pub unsafe fn freeContext[T: ~Copy](data: Pointer[Void])
~~~

- `allocate` da memoria a ceros para `count` valores del asignador de C, así
  que C puede liberarla; `free` la devuelve, igual que la de `toCString`,
  `context` o el `malloc` de C, y `none` no hace nada. Un `count` negativo
  produce un pánico.
- `copy` copia `count` valores; las regiones pueden solaparse.
- `toCString` copia el texto con un byte cero al final para que C lo guarde; un
  byte cero dentro produce `P0016`. `fromCString` lee un string de C hasta su
  byte cero, y los bytes que no son UTF-8 pasan a ser U+FFFD.
- `toCChars` y `fromCChars` hacen lo mismo con un array de C de un struct,
  como `@count(16) name: CChar`: el primero rellena con ceros hasta `count` y
  produce un pánico si el texto y un cero no caben.
- `writeCString` escribe el texto en un buffer de C de `capacity` bytes: lo
  que cabe con un byte cero detrás, sin partir un carácter, y da los bytes del
  texto entero sin el cero, como `snprintf`, de modo que un resultado que no
  es menor que `capacity` dice que se cortó. Con `capacity` 0 no escribe nada;
  una negativa o un byte cero dentro del texto producen un pánico.
- `context` guarda una copia del valor en memoria de C y da su dirección, el
  `void*` que las APIs de C devuelven a una función que llaman;
  `fromContext[T]` lee el valor, que debe ser un `T`, y `freeContext[T]` lo
  suelta y devuelve la memoria.

#### Interfaces, GUID y texto de Windows

Lo que una interfaz de C (lenguaje 16.16) necesita:

~~~tondo pseudocode
pub extern type Guid = { data1: UInt32, data2: UInt16, data3: UInt16, @count(8) data4: Byte }
pub const Guid.Empty: Guid
pub fn Guid.parse(text: String): Guid?          // un literal se lee al compilar (E1708)
pub type HResult = Int32
pub const HResult.Ok, False, Fail, NoInterface, OutOfMemory, NotImplemented, InvalidArgument: HResult
pub fn HResult.isOk(self): Bool                 // no negativo
pub fn HResult.isFailure(self): Bool            // negativo
pub annotation Interface = { id: String = "" }
pub trait Unknown { queryInterface, addRef, release }   // IUnknown, con UnknownObject
pub trait Implemented                           // lo implementa el compilador
pub fn object[T: Implemented](value: T): Pointer[Void]
pub alias WideString = Pointer[UInt16]
pub fn toWide(text: String): WideString
pub unsafe fn writeWide(text: String, to: WideString, capacity: Int): Int
pub unsafe fn fromWide(text: WideString, count: Int? = none): String
~~~

`Guid` se muestra como `00000000-0000-0000-c000-000000000046`, y `parse` lee
ese texto con o sin llaves y con dígitos de cualquier caja. `HResult` se
muestra como `0x80004002: No such interface supported` para los que Windows
nombra y como el número para los demás; su signo dice si falló, de modo que
`HResult.False` (`S_FALSE`) no falla. `toWide` da una copia en UTF-16 con su
cero, que `free` devuelve, y un texto con un carácter cero dentro es un pánico;
`fromWide` lee hasta su cero, o `count` unidades, y lo que no es UTF-16 da
U+FFFD. `writeWide` escribe el texto en UTF-16 en un buffer de C de
`capacity` unidades como `writeCString` lo escribe en bytes: lo que cabe con
su cero, sin partir un par de UTF-16, y da las unidades del texto entero, que
es lo que responde un `GetName` de COM.

#### Librerías compartidas

`Library` carga una librería compartida mientras el programa corre, da sus
funciones y sus valores, y la descarga:

~~~tondo pseudocode
pub type Library
pub type Function[F]
pub enum LibraryError { NotLoaded(String), NoSymbol(String), NotUnloaded(String), Closed }
pub fn Library.open(path: String, global: Bool = false): Library ! LibraryError
pub unsafe fn Library.openUnloadable(path: String, global: Bool = false): Library ! LibraryError
pub fn Library.named(name: String, version: String? = none, global: Bool = false): Library ! LibraryError
pub fn Library.program(): Library
pub unsafe fn Library.function[F](self, name: String): Function[F] ! LibraryError
pub unsafe fn Library.pointer[T](self, name: String): Pointer[T] ! LibraryError
pub fn Library.has(self, name: String): Bool
pub fn Library.path(self): String
pub unsafe fn Library.close(self): !LibraryError
pub fn Function[F].raw(self): F
pub fn libraryFileName(name: String, version: String? = none): String
~~~

- `Library` es un handle (16.11 del lenguaje): una copia nombra la misma
  librería cargada. Es `Copy`, `Send` y `Share`. `LibraryError` tiene
  `Display`, con su mensaje.
- `open(path)` carga el archivo de esa ruta, que si no es absoluta se toma del
  directorio actual aunque no tenga `/`: `open` nunca busca. Los símbolos se
  resuelven al cargarla, y quedan privados de la librería salvo con `global`,
  que los ofrece a las que se carguen después.
- `named(name, version)` carga por nombre, y busca como el sistema: el archivo
  es `libraryFileName(name, version)`, que en Linux es `lib<name>.so` y, con
  versión, `lib<name>.so.<version>`, y en macOS `lib<name>.dylib` y
  `lib<name>.<version>.dylib`.
- `program()` es el propio programa con las librerías con que arrancó. No se
  descarga nunca: `close()` sobre ella es `LibraryError.NotUnloaded`, y su
  `path()` es el del ejecutable.
- `function[F](name)` da una función como `Function[F]`. `F` es un tipo
  `extern fn`, también uno variádico; otro `F` es un error de compilación. Es
  `unsafe` porque nada comprueba que la función tenga ese tipo.
- Un `Function[F]` se llama como el `extern fn` que guarda: `f(argumentos)`,
  dentro de `unsafe`, con las reglas de una llamada a C (16.16 del lenguaje).
  Es un valor `Copy`, `Send` y `Share`, y mantiene cargada su librería. `raw()`
  da el `extern fn` sin más, para dárselo a C como callback o guardarlo donde
  un `Function` no cabe: no mantiene nada cargado.
- `pointer[T](name)` da la dirección de un valor que la librería publica, que
  no mantiene nada cargado, como cualquier puntero; `has(name)` dice si la
  librería publica ese nombre.
- Preguntar a una librería cerrada por una función, un puntero o un nombre es
  `LibraryError.Closed`, y `has` es `false`.
- Una librería es *descargable* cuando se abrió con `openUnloadable` o cuando
  la construyó Tondo, que `Library` reconoce por la entrada que termina su
  runtime, `tondo_library_stop` (7.7 del toolchain): cuando se va su último
  dueño, la última copia de su `Library` y el último `Function` tomado de
  ella, se descarga como lo hace `close()`, y un error entonces se descarta.
  Una librería que no es descargable sigue cargada hasta que el programa
  termina. `openUnloadable` es `unsafe` porque el programa
  promete lo que Tondo no ve: que cuando se van sus dueños la librería no
  tiene ningún thread corriendo, ningún callback dejado al sistema o a otra
  librería y nada que correr al terminar el programa.
- `close()` descarga ahora, sea cual sea la librería y como se abriera. A una
  que construyó Tondo le termina antes su runtime, con esa entrada. Es
  `unsafe`: el programa promete que nada tomado de ella se usa después y que
  ningún código suyo está corriendo. Si el sistema se niega, es
  `LibraryError.NotUnloaded` y la librería sigue abierta; cerrar dos veces es
  `LibraryError.Closed`. Si la memoria se va lo decide el sistema, que puede
  quedarse con una librería que se le pidió descargar: Tondo solo dice lo que
  el sistema dice.
- Un programa que puede llegar a `Library.open`, `openUnloadable`, `named` o
  `program` y se compila con `--static` o con `--target` es un error de
  compilación: un ejecutable estático no carga librerías (7.8 del toolchain).
- Son llamadas de C y pueden tardar, como leer un archivo: siguen la regla de
  cualquier llamada de C, y otro worker ocupa el sitio del que se queda en
  ella.

### 19.4 Una sola implementación vigente

El compilador, la VM y los adapters pueden usar detalles internos distintos,
pero solo implementan una identidad pública y un contrato fuente. Cuando el
contrato cambia antes de la primera release, esos detalles, sus tests y la
conformidad se migran en el mismo bloque; no queda un bridge anterior activo.

---

## 20. Checklist de publicación

STD-0.1 puede publicarse como 0.1.0 únicamente cuando:

- [ ] Cada superficie del catálogo tiene firmas exactas.
- [ ] Prelude y namespace permanecen coherentes con el lenguaje.
- [ ] PackageId, content hash y API hash son finales.
- [ ] La matriz edición/target/perfil/capabilities está versionada.
- [ ] Todas las unidades privilegiadas están fijadas por hash.
- [ ] No existe búsqueda ambiental o de red durante compilación.
- [ ] Cada API documenta errores, pánicos, ownership, esperas, orden y coste.
- [ ] Todas las capabilities ausentes producen rechazo estático.
- [ ] Los tipos y errores tienen un propietario canónico.
- [ ] Los módulos core no dependen de host.
- [ ] Los recursos tienen una acción de salida y una operación de cierre probadas.
- [ ] Los ejemplos son ejecutables.
- [ ] La matriz de evidencia cubre las seis dimensiones.
- [ ] La suite estándar pasa sobre la VM.
- [x] `std.testing` se prueba mediante `tondo test`.
- [ ] Los programas representativos de texto, colecciones, archivos y procesos
      pasan el gate estricto.
- [ ] La distribución es reproducible byte a byte.
- [ ] Providers y generators son herméticos, deterministas y están fijados.
- [ ] JSON, MessagePack y Protobuf pasan interoperabilidad, fuzzing, streaming y
      límites.
- [ ] Cada hot path tiene oracle escalar, equivalencia de kernels y gate de
      rendimiento multidimensional.
- [ ] El corpus vivo Tondo 0.1 se regenera y pasa contra la distribución actual.
- [ ] Todo lo diferido está ausente o identificado fuera de `std`.

Hasta cerrar esta lista, el documento puede ser normativo para las reglas base
sin que exista una release pública completa de STD-0.1.

### 14.42 `std.debug`

`std.debug` deja que un tipo decida cómo lo muestra el depurador (7.6 del
toolchain): un tipo que implementa `debug.View[T]` se muestra como el valor
`T` que da `view`, con sus partes, sus páginas y sus expresiones, también
dentro de otros valores, y el valor tal cual queda a mano como `raw()`, en
`print x.raw()` y entre sus partes.

~~~tondo
import std.debug

type Stack = { top: Int?, below: Array[Int] }

impl debug.View[Array[Int]] for Stack {
    fn view(self): Array[Int] {
        match self.top {
            some(top) => self.below.concat([top])
            none => self.below
        }
    }
}
~~~

```tondo
pub trait View[T] {
    fn view(self): T
}
```

`view` corre en la tarea parada mientras el programa está quieto, y sus
líneas no paran: solo debe leer. Un pánico en ella termina el programa,
como cualquier pánico. Un build sin `--debug` la llama solo al mostrar un
valor en un logpoint, en un volcado o en una parada de `tondo debug`, y uno
sin logpoints no la llama nunca.
