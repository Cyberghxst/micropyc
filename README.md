# pic-compiler

Compila código estilo **Python / MicroPython** directo a código máquina
de **PIC16F877A** (palabras de instrucción de 14 bits) y produce un
archivo **Intel HEX** listo para grabar. Sin herramientas externas: no
usa gpasm ni SDCC, el ensamblador/codificador está construido dentro
del proyecto. Está escrito en Rust, sin dependencias (solo `std`),
para aprender compiladores y Rust al mismo tiempo.

Ojo con lo que es y lo que no es: **no es MicroPython corriendo en el
PIC**. Un 16F877A tiene 368 bytes de RAM; ningún intérprete cabe ahí.
Es un **compilador** que acepta un subconjunto de Python con la forma
de MicroPython (`from machine import Pin`, `led.on()`,
`time.sleep(0.5)`) y lo traduce a `.hex` en tu computadora. No hay
REPL ni consola en el chip: escribes, compilas, grabas.

```python
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
boton = Pin("RB1", Pin.IN)

while True:
    if boton.value():
        led.on()
    else:
        led.off()
    time.sleep(0.5)
```

La sintaxis original estilo **BDFD** (`$funcion[campo;campo]`, la misma
idea de BDJS y aoi.js) **sigue soportada** en archivos `.pic`: ambos
frontends producen el mismo AST y comparten codegen, ensamblador y
escritor HEX. El pipeline es el clásico:

```
lexer -> parser -> AST -> codegen -> Intel HEX
```

## Cómo correrlo

```sh
cargo run -- examples/blink.py
cargo run -- examples/blink.pic   # la sintaxis $ de siempre
cargo test
```

La sintaxis se elige por extensión: `.py` es Python, `.pic` es `$`.
Compilar genera dos salidas **junto al archivo fuente**:

- `blink.asm` — listado legible: dirección, palabra codificada,
  etiquetas y mnemónicos, para que veas exactamente qué generó tu código.
- `blink.hex` — Intel HEX con checksums y la palabra de configuración
  en `0x2007`, listo para tu programador.

(Como las salidas llevan el mismo nombre base, `blink.py` y
`blink.pic` en la misma carpeta comparten `blink.asm`/`blink.hex`;
en los ejemplos de este repo generan el mismo código, así que no pasa
nada.)

## El lenguaje Python

No hay `main()`: las instrucciones de nivel superior corren en orden
desde el reset, y si el programa se acaba, el PIC se queda detenido
en un lazo. Bloques por **indentación**, como Python de verdad: 4
espacios (o tabs, pero no mezcles), comentarios con `#`, y `:` al
final de `if`/`while`/`for`/`def`. También se vale la suite en la
misma línea (`if x: led.on()`) y separar instrucciones con `;`.

### Pines: `machine.Pin`

```python
from machine import Pin      # o: import machine  ->  machine.Pin(...)
led = Pin("RB0", Pin.OUT)
boton = Pin("RB1", Pin.IN)
```

- El nombre del pin es un string: `"RB0"`–`"RB7"`, `"RC0"`–`"RC7"`,
  `"RD0"`–`"RD7"`. PORTA y PORTE no están todavía: van ligados al ADC
  y al puerto esclavo paralelo, y necesitan configuración extra.
  Ojo: en el 16F877A varios pines de PORTC comparten función con
  periféricos (USART en RC6/RC7, I2C en RC3/RC4, etc.); como E/S
  digital simple funcionan mientras no actives esos periféricos.
- Crear el pin ya configura su dirección (TRISx): no hay paso aparte.
- Métodos: `led.on()`, `led.off()`, `led.value()` para leer (0 o 1,
  usable en condiciones y expresiones), `led.value(0|1)` para
  escribir — también acepta una expresión, `led.value(x)`, que
  enciende si `x` no es cero — y `led.toggle()` (extra, no es de
  MicroPython estándar). Escribir un pin creado con `Pin.IN` es error
  de compilación. Un pin se puede aliasar: `otro = led`.
- Sin `pull=Pin.PULL_UP`: usa resistencia externa pull-up/pull-down,
  como en el hardware clásico. Un pin de entrada sin resistencia
  queda flotando y lee valores al azar.

### Tiempo: `time.sleep`

```python
import time                  # o: from time import sleep, sleep_ms
time.sleep(0.5)              # segundos, acepta fracciones
time.sleep_ms(20)            # milisegundos enteros
time.sleep_us(5000)          # microsegundos, mínimo 1000 (resolución 1 ms)
```

Con variable también funciona: `time.sleep_ms(x)` espera `x`
milisegundos y `time.sleep(x)` espera `x` segundos (por dentro es un
lazo con un contador oculto). El delay es **aproximado**: asume cristal
de 4 MHz y un lazo `DECFSZ` calibrado a ojo (~1.004 ms por cada ms
pedido). Con otro cristal el tiempo escala en proporción. Un sleep
literal de más de 60 segundos es error: usa un lazo.

### Variables y expresiones

- Asignación normal: `x = 5`, `x += 1`, `x -= 1`, `x *= 3`. La
  primera asignación declara la variable. Todo es **`u8`** (0–255) en
  la RAM del banco 0 desde `0x20`, y desborda en silencio como el
  hardware (255 + 1 = 0).
- Operadores `+` y `-` entre expresiones, con paréntesis y la
  precedencia de Python. Literales en decimal, `0x` hex, `0b`
  binario, `0o` octal y con `_` (`1_000`).
- Las expresiones de puros literales se pliegan exactas al compilar:
  `x = 10 // 3` vale 3 y `x = 200 + 100 - 100` vale 200, pero
  `x = 300` y `x = 200 + 100` son error porque no caben en `u8`.
- **Multiplicación**: el PIC16 no tiene instrucción de multiplicar.
  `x * 3` (variable por constante chica, 0–16) se convierte en sumas
  repetidas; `x * y` es error claro. **División/módulo** de variables
  tampoco hay (`x // 2` es error); entre literales sí se pliega.
- Comparaciones `==`, `!=`, `<`, `>`, `<=`, `>=` en condiciones.
  `True`/`False`, `not`, y condición pelona: `if boton.value():` e
  `if x:` significan «distinto de cero». **Sin `and`/`or`** todavía:
  anida `if`s. Sin comparaciones encadenadas (`0 < x < 5`).
- Los floats solo existen dentro de `time.sleep(...)`; los strings
  solo como nombre de pin. Sin listas, dicts, tuplas ni clases:
  cada variable es un solo `u8`. Sin `print()`: el PIC no tiene
  consola (mira un LED).

### Control de flujo y funciones

```python
if x == 1:
    led.on()
elif x == 2:
    led.off()
else:
    led.toggle()

while x < 10:
    x += 1

for i in range(5):        # 0, 1, 2, 3, 4 (fin exclusivo)
    led.toggle()
for i in range(1, 5):     # 1, 2, 3, 4
    total += i
```

- `for` solo acepta `range(n)` o `range(a, b)`, contando de 1 en 1
  (el `range` con paso distinto de 1 es error). El límite se evalúa
  **una sola vez** antes del lazo. Se pueden anidar `for` con
  variables distintas (hasta 8 niveles en el código principal, 4
  dentro de una función); reusar la variable del lazo que envuelve
  es error. Sin `break`/`continue` todavía: usa una variable bandera
  en la condición del `while`.
- `def nombre(param1, param2):` con `return expr` o `return` a secas
  (devuelve 0, igual que llegar al final del cuerpo). Las definiciones
  van solo en el nivel superior, pero pueden estar antes o después
  del código que las llama. Sin valores por defecto ni `*args`.
  Los parámetros son ranuras `u8` privadas de cada función (un
  parámetro puede llamarse igual que una global: dentro gana el
  parámetro). El valor de retorno viaja en el registro W y se puede
  usar en expresiones: `parpadeo(doble(2))`.
- **Sin recursión**, directa ni mutua: los parámetros viven en
  ranuras estáticas, así que una función no puede estar activa dos
  veces; el compilador reporta el ciclo (`f -> g -> f`).
- Alcance plano, como la sintaxis `$`: las variables son globales.
  Una asignación dentro de una función a un nombre nuevo crea una
  global que se reinicializa en cada llamada; asignar a una global
  existente la modifica. Solo los parámetros son privados. Si un
  lazo principal llama a una función, no reutilices el nombre de su
  contador dentro de la función.
- Imports: solo `machine` (con `Pin`) y `time` (con `sleep`,
  `sleep_ms`, `sleep_us`), en el nivel superior. Otro módulo es
  error claro. Sin alias (`import time as t` no se vale).

Los errores de compilación traen número de línea y dicen qué hacer:
indentación que no cuadra, pin inválido, método desconocido, variable
no definida, escribir un pin de entrada, literal que no cabe en `u8`,
import que no existe, etc.

### Equivalencias MicroPython → qué genera

| Escribes | Equivale a (sintaxis `$`) | Qué genera |
|---|---|---|
| `led = Pin("RB0", Pin.OUT)` | `$pinMode[RB0;output]` | `BSF STATUS,RP0` + `BCF TRISB,0` + `BCF STATUS,RP0` |
| `boton = Pin("RB1", Pin.IN)` | `$pinMode[RB1;input]` | idem con `BSF TRISB,1` |
| `led.on()` / `led.off()` | `$setPin[RB0;1]` / `$setPin[RB0;0]` | `BSF PORTB,0` / `BCF PORTB,0` |
| `boton.value()` | `$getPin[RB1]` | `MOVLW 0` / `BTFSC PORTB,1` / `MOVLW 1` |
| `led.value(x)` | `$if[$get[x]!=0;$setPin[RB0;1];$setPin[RB0;0]]` | comparación + `BSF`/`BCF` |
| `time.sleep(0.5)` | `$delay[500]` | `MOVLW 250` + `CALL __delay_ms`, dos veces |
| `time.sleep_ms(x)` | — | lazo `for` oculto con `$delay[1]` por vuelta |
| `x = 5` / `x += 1` | `$let[x;5]` / `$set[x;$sum[$get[x];1]]` | `MOVLW`/`ADDWF` + `MOVWF x` |
| `if x < 10:` | `$if[$get[x]<10;...]` | resta `SUBWF` + revisar banderas Z/C |
| `for i in range(5):` | `$for[i;0;5;...]` | contador + límite guardado, prueba `i < fin` |
| `def f(n): return n * 2` | `$fn[f;n;$return[$sum[$get[n];$get[n]]]]` | subrutina tras el main, retorno en W |

### Ejemplos Python

- `examples/blink.py` — parpadeo en RB0 (25 palabras, el mismo código
  máquina que `blink.pic`).
- `examples/button.py` — botón en RB1 enciende el LED de RB0, con
  `time.sleep_ms(20)` de antirrebote simple (31 palabras). Asume
  pull-down: lee 1 al presionar. Con pull-up es al revés y la
  condición sería `if not boton.value():`.
- `examples/counter.py` — cuenta de 0 a 10 y enciende RB1
  (31 palabras).
- `examples/funciones.py` — `def` con parámetros y retorno,
  `for i in range(veces)` y `return n * 2` (55 palabras).

## El IDE

También hay una carcasa de IDE local, sin dependencias y sin internet:
un segundo binario que sirve una página de editor desde tu propia
máquina.

```sh
cargo run --bin pic-ide
```

Y abres <http://127.0.0.1:7878> en el navegador. Al arrancar imprime
`IDE listo en http://127.0.0.1:7878`; si el puerto ya está ocupado, lo
dice con un error claro. Para detenerlo, `Ctrl+C` en la terminal.

Lo que trae la página (tema oscuro, todo incrustado en el binario, sin
CDN):

- Editor con números de línea y resaltado de sintaxis para **ambas**
  sintaxis: palabras Python (`def`, `while`, `Pin`, `time`...),
  strings, comentarios `#` y `//`, funciones `$...`, números y pines
  `RB0`–`RD7`. `Tab` inserta 4 espacios.
- Selector de ejemplos: los `.py` primero (blink, button, counter,
  funciones) y los clásicos `.pic` después. Al abrir arranca con
  `blink.py`. Los ejemplos son puntos de partida de solo lectura: al
  cargarlos el archivo queda como «blink.py (ejemplo)» y **Guardar**
  te pide un nombre, para guardar tu copia sin tocar el ejemplo.
- **Compilar** (o `Ctrl+Enter`) detecta la sintaxis sola: si el código
  trae una llamada `$funcion[` es `.pic`, si no es Python. Muestra el
  `.asm` y el `.hex` en pestañas y cuántas palabras salieron
  («Compilado: 25 palabras»). Si hay error, lo muestra con su número
  de línea y te lleva a esa línea del editor.
- **Archivos en `proyectos/`**: tus programas se guardan en la carpeta
  `proyectos/` junto a donde corre el servidor (se crea sola al
  arrancar). **Nuevo** limpia el editor con una plantilla Python,
  **Guardar** (o `Ctrl+S`) escribe el archivo ahí — si es «sin título»
  o un ejemplo, primero te pide el nombre, sugiriendo la extensión
  que va con tu código (`.py` o `.pic`) —, **Guardar como** siempre
  pide nombre, y la lista **Archivos** con el botón **Abrir** carga
  cualquier `.py`/`.pic` de la carpeta. El nombre actual se ve en la
  barra superior, con un ● cuando hay cambios sin guardar; abrir otro
  archivo, cargar un ejemplo o dar **Nuevo** con cambios pendientes
  te pide confirmación antes de descartarlos. Los nombres solo pueden
  llevar letras, números, `.`, `_` y `-`, y deben terminar en `.py` o
  `.pic`: nada de rutas, para que ningún archivo salga de
  `proyectos/`.
- Botón **Descargar .hex**: baja el último HEX compilado como
  `programa.hex`, listo para grabar con tu programador.

Por debajo es HTTP/1.1 hecho a mano sobre `std::net::TcpListener`
(`src/bin/ide.rs`, la página vive en `assets/ide.html` y se incrusta
con `include_str!`): `GET /` sirve el editor, `POST /compile` recibe
el código fuente y responde JSON, `GET /files` lista los `.py`/`.pic`
de `proyectos/`, y `GET`/`POST /file?name=x.py` lee y escribe un
programa de esa carpeta (con el nombre validado de forma estricta).
Atiende una petición a la vez, que para un solo usuario local sobra.

## La sintaxis `$` (clásica, sigue soportada)

Todo es una llamada `$funcion[campo;campo]`, sin operadores infijos.
Los campos se separan con `;`, los bloques se anidan con corchetes y
los comentarios van con `//`. Es el mismo backend: un programa `.pic`
y su equivalente `.py` generan el mismo código máquina.

```text
// Parpadeo en RB0
$pinMode[RB0;output]
$while[true;
  $setPin[RB0;1]
  $delay[500]
  $setPin[RB0;0]
  $delay[500]
]
```

Las funciones que existen:

- `$pinMode[RD0;output]` / `$pinMode[RB1;input]` — dirección de un
  pin (puertos B, C y D; ver la tabla de equivalencias).
- `$setPin[RD0;1]` / `$setPin[RB0;0]` — escribir un pin (solo 0 o 1).
- `$getPin[RB1]` — leer un pin como expresión (0 o 1).
- `$delay[500]` — espera aproximada en milisegundos.
- `$let[x;5]` declara una variable `u8`; `$set[x;expr]` asigna;
  `$get[x]` la lee dentro de una expresión.
- `$sum[a;b]` y `$sub[a;b]` — suma y resta, anidables. Todo es `u8`
  y desborda en silencio.
- `$if[cond;...;...]` (el else es opcional), `$while[cond;...]`,
  `$for[i;inicio;fin;...]` (fin exclusivo, evaluado una sola vez,
  contador auto-declarado si es nuevo).
- `$fn[nombre;param1;...]` define una función (solo nivel superior,
  antes o después de quien la llama), `$call[nombre;args]` la llama
  como instrucción o como expresión, `$return[expr]` devuelve un
  valor en W (`$return[]` o llegar al final devuelve 0).
- La condición es `true`, `false` o una comparación entre expresiones:
  `==`, `!=`, `<`, `>`, `<=`, `>=`.
- Literales en decimal, `0x` hex y `0b` binario. Los espacios
  alrededor de campos, `;` y comparaciones no importan.

Ejemplos `.pic`: `blink` (25 palabras), `counter` (cuenta a 10 y
enciende RB1), `sequence` (dos LEDs alternando, para ver el anidado),
`button` (botón con antirrebote), `for` (parpadea RD0 cinco veces,
33 palabras) y `funciones` (55 palabras). Los errores traen número de
línea igual que en Python.

## Detalles que vale la pena mirar en el código

- **`src/python.rs`** — el frontend Python: un lexer que genera
  tokens `INDENT`/`DEDENT`/`NEWLINE` como el de CPython (las líneas
  en blanco y de comentario no afectan la indentación, y dentro de
  paréntesis se puede partir una línea), un parser descendente
  recursivo con la precedencia de Python, y una traducción semántica
  al AST compartido: `led.value(x)` se vuelve un `if`, `x * 3` se
  vuelve sumas repetidas, `time.sleep_ms(x)` se vuelve un `for`
  oculto, y todo lo que no cabe en el PIC es un error con línea y
  explicación, no un silencio.
- **`src/parser.rs`** — el parser de la sintaxis `$`. Lo interesante:
  no hay una pasada que «parta campos»; cada `$funcion[...]` anidada
  consume sus propios `;` y `]` al parsearse.
- **`src/asm.rs`** — la tabla de codificación de instrucciones
  (MOVLW, BSF, DECFSZ, GOTO...) y un ensamblador de dos pasadas que
  resuelve etiquetas a direcciones.
- **`src/codegen.rs`** — cómo una expresión se evalúa en el registro W
  usando temporales, y cómo las comparaciones se reducen a una resta
  (`SUBWF`) más revisar las banderas Z y C de STATUS. Ahí está
  explicado por qué `a < b` es «hubo préstamo» (C = 0).
- **Dirección de pin** cambia de banco: los TRISx están en el banco 1
  (`0x86`/`0x87`/`0x88`), así que el código generado pone
  `STATUS.RP0`, toca TRISx y limpia RP0. La instrucción lleva el
  mismo `f` de 7 bits que PORTx; lo único que cambia es el banco.
- **`for`** guarda el límite en una ranura dedicada por nivel de
  anidamiento (`__for_limit0` en `0x72`, etc.), fuera del alcance de
  los temporales de expresión, para que el cuerpo nunca lo pise.
- **Funciones y niveles de llamada**: una llamada puede ocurrir con
  un valor estacionado en un temporal, una comparación a medias o un
  `for` en curso, y la función llamada necesita su propio espacio de
  trabajo. Por eso los temporales, `__cmp` y los límites de `for` se
  asignan por *nivel de llamada*: el código principal es el nivel 0
  y cada función queda un nivel arriba de su llamador más profundo.
  Como la recursión está prohibida, ningún marco activo comparte
  nivel con su llamador y nada se pisa.
- **Palabra de configuración** `0x3E32` en `0x2007`: oscilador HS,
  watchdog apagado, LVP apagado, protección de código apagada. El
  desglose bit por bit está en `src/lib.rs`.

## Límites actuales

- **No es MicroPython**: no hay intérprete ni REPL en el PIC, ni
  `print`, ni clases propias, listas, dicts, strings (salvo el nombre
  del pin) ni floats (salvo en `time.sleep`). Es un subconjunto de
  Python con forma de MicroPython que compila a `.hex`.
- Solo `u8`, puertos B, C y D (sin A/E todavía) y sin interrupciones.
  Los `for` se anidan hasta 8 niveles en el código principal y 4
  dentro de una función.
- Multiplicación solo por constante chica (0–16) sobre una variable;
  división/módulo de variables no hay. Sin `and`/`or`, sin
  `break`/`continue`, sin recursión.
- Ojo con la pila de hardware: el 16F877A guarda solo 8 direcciones
  de retorno, y el delay ya usa un nivel, así que cadenas de llamadas
  muy profundas son responsabilidad tuya.
- Las variables siguen con alcance plano (ver arriba): solo los
  parámetros son privados de cada función.
- El delay es **aproximado** (cristal de 4 MHz supuesto, ~1.004 ms
  por ms pedido, sin contar el CALL).
- Hay espacio para 64 bytes en el banco 0 entre variables,
  parámetros y bloques de trabajo por nivel de llamada.
- El programa debe caber en la página 0 (2048 palabras); no hay
  manejo de páginas todavía.
- Escribir un pin usa `BSF`/`BCF` sobre el puerto, que en el 16F877A
  es lectura-modificación-escritura: con cargas pesadas en varios
  pines puede dar sorpresas, es un clásico de este chip.

## Ejercicios siguientes sugeridos

1. **`break`/`continue`**: salir de un `while`/`for` antes de tiempo.
   Habría que llevar las etiquetas de salida en codegen; el frontend
   Python ya los parsea y hoy los rechaza con error claro.
2. **`and`/`or` en condiciones**: con cortocircuito, bajando a saltos
   anidados en codegen (hoy el error sugiere anidar `if`s).
3. **Multiplicación completa** `x * y` por sumas repetidas en una
   subrutina del compilador, para sentir por qué los PIC chicos no
   traen instrucción de multiplicar.
4. **Ponerle nombre** al lenguaje y al IDE: ya tienen dos sintaxis,
   editor, funciones, puertos y ejemplos; solo les falta identidad.
