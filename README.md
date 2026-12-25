# micropyc

**micropyc** — *a MicroPython-style compiler for PIC microcontrollers.*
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

> micropyc no está afiliado al proyecto MicroPython oficial; solo toma
> prestada la forma de su sintaxis.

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

El pipeline es el clásico:

```
lexer -> parser -> AST -> codegen -> Intel HEX
```

> Nota histórica: el proyecto nació como **pic-compiler**, con una
> sintaxis propia estilo BDFD (`$funcion[campo;campo]`); esa sintaxis se
> retiró, el proyecto pasó a solo sintaxis estilo MicroPython y se
> renombró a **micropyc** el 2026-12-24, incluido el repositorio en
> GitHub.

## Cómo correrlo

```sh
cargo run -- examples/blink.py
cargo test
```

El binario del compilador se llama `micropyc`
(`micropyc examples/blink.py` si lo instalas con `cargo install --path .`).

Solo se compilan archivos `.py` (un `.pic` u otra extensión es error
claro). Compilar genera dos salidas **junto al archivo fuente**:

- `blink.asm` — listado legible: dirección, palabra codificada,
  etiquetas y mnemónicos, para que veas exactamente qué generó tu código.
- `blink.hex` — Intel HEX con checksums y la palabra de configuración
  en `0x2007`, listo para tu programador.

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
  `"RD0"`–`"RD7"`. PORTA y PORTE no son digitales aquí: son las
  entradas del ADC (ver la sección siguiente), y pedirlos como
  `Pin` es error que te apunta a `ADC(...)`.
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

### Sensores analógicos: `machine.ADC`

```python
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))     # forma canónica MicroPython
led = Pin("RB0", Pin.OUT)

while True:
    valor = sensor.read()    # 0..255
    if valor > 128:
        led.on()
    else:
        led.off()
    time.sleep_ms(100)
```

- `sensor.read()` hace una conversión y regresa un `u8` de **0 a
  255** (0 = 0 V, 255 = VDD): son los 8 bits altos del ADC de
  10 bits, justificado a la izquierda en `ADRESH`. Se usa como
  cualquier valor: en asignaciones, expresiones y condiciones
  (`if sensor.read() > 128:`). Y `sensor.read_u16()` regresa la
  conversión completa de **10 bits, 0 a 1023**, como `u16`
  (ver la sección de enteros de 16 bits): `valor =
  sensor.read_u16()`, `if sensor.read_u16() > 512:`. Usarlo
  donde se espera un `u8` es error que sugiere asignarlo a una
  variable `u16` o convertir con `u8(...)`. También se vale
  `ADC("RA0")` sin el `Pin(...)` de
  adentro, aliasar (`otro = sensor`) y crear varios ADC en canales
  distintos: cada `read()` selecciona su canal.
- Los 8 canales del 16F877A:

  | Canal | Pin | Canal | Pin |
  |---|---|---|---|
  | AN0 | RA0 | AN4 | RA5 |
  | AN1 | RA1 | AN5 | RE0 |
  | AN2 | RA2 | AN6 | RE1 |
  | AN3 | RA3 | AN7 | RE2 |

  Ojo: **RA4 no tiene canal ADC**. Pedir un pin no analógico
  (`ADC(Pin("RB0"))`) es error con línea que lista los válidos, y
  usar el mismo nombre para un `Pin` digital y un `ADC` también.
- La configuración se emite **una sola vez** al inicio del programa,
  aunque haya varios ADC: `ADCON1` con `ADFM=0` (izquierda) y el
  `PCFG` que deja analógicos los canales que usas con referencia
  **Vref = VDD/VSS**, los `TRIS` de esos pines como entrada, y
  `ADON=1`. Cada lectura selecciona el canal en `ADCON0`, espera
  ~20 µs de adquisición, pone `GO/DONE` y espera a que el hardware
  lo limpie. El reloj de conversión es **Fosc/8** (a 4 MHz,
  TAD = 2 µs, dentro de la especificación).
- **Compromiso del hardware (PCFG):** el 16F877A no deja elegir
  pines analógicos uno por uno; solo hay unas cuantas combinaciones
  fijas. micropyc elige la que deja analógicos tus canales y la
  menor cantidad de pines extra, pero a veces quedan analógicos
  pines que no lees: por ejemplo, leer solo RA1 deja también RA0 y
  RA3 analógicos, y leer cualquier pin de PORTE (RE0–RE2) junto
  con otros puede dejar **los ocho** analógicos. Esos pines extra
  no sirven como digitales en ese programa (de todos modos PORTA y
  PORTE no son digitales en micropyc) y su lectura digital sería
  0. El `.asm` generado dice qué quedó analógico:
  `PCFG=1110 (AN0 analog, Vref=VDD/VSS)`.
- La impedancia de la fuente importa, como en el hardware clásico:
  un potenciómetro de 10 kΩ o menos va bien; una fuente de alta
  impedancia carga mal el sample-and-hold en los ~20 µs de
  adquisición y la lectura sale baja o inestable.

### PWM: `machine.PWM`

```python
from machine import PWM, Pin
import time

motor = PWM(Pin("RC2"), freq=1000, duty_u16=32768)
while True:
    for i in range(256):       # rampa 0..255
        motor.duty_u8(i)
        time.sleep_ms(10)
```

- Solo hay dos salidas PWM en el 16F877A: **RC2 (CCP1)** y
  **RC1 (CCP2)**. Pedir otro pin es error que lo dice. También se
  vale `PWM("RC2", freq=1000)`, la frecuencia posicional
  `PWM(Pin("RC2"), 1000)`, aliasar (`otro = motor`) y usar los dos
  canales a la vez. El mismo pin no puede ser `Pin` digital y PWM,
  y no puede haber dos objetos PWM en el mismo canal.
- **`freq=` es obligatoria y literal** (entero en Hz): el periodo
  de Timer2 se fija al compilar. A 4 MHz el rango posible es
  **244 a 250000 Hz**. Ojo con el servo clásico: **50 Hz no sale
  de Timer2** (su piso es ~244 Hz); un servo necesita otra técnica
  (pulso por software o Timer1), todavía no soportada, y pedir
  `freq=50` es error que lo explica. micropyc elige solo el
  prescaler (1, 4 o 16) y `PR2` que más se acercan a la
  frecuencia pedida con la mayor resolución de duty; la
  frecuencia real puede diferir un poco de la pedida y el `.asm`
  la dice: `PR2: period 250 counts, prescaler 4, 1000 Hz
  (requested 1000 Hz)`. Por ejemplo, `freq=244` da 244.1 Hz
  reales y `freq=3906` da 3906.2 Hz.
- **Los dos canales comparten Timer2**, así que RC1 y RC2 siempre
  van a la **misma frecuencia**; solo el duty es independiente.
  Crear el segundo canal con otra `freq` es error que lo explica.
  La configuración se emite **una sola vez** al inicio del
  programa: pines como entrada mientras se configura, `PR2`,
  duty 0, modo PWM en `CCPxCON`, Timer2 encendido y recién
  entonces los pines como salida, para que la salida arranque
  limpia en 0 %.
- **Duty**, en dos sabores estilo MicroPython:
  - `motor.duty_u16(x)`: `x` literal de **0 a 65535** se escala a
    los **10 bits** completos del hardware (0 = siempre apagado,
    65535 = siempre encendido, sin glitches en los extremos).
    Con una **variable `u16`** (`motor.duty_u16(nivel)`) también
    funciona: se redondea al paso de 1/256 más cercano y se
    escala con la misma subrutina de `duty_u8`, así que en
    tiempo de ejecución la resolución es de 256 niveles
    (0 y 65535 exactos en los extremos).
  - `motor.duty_u8(x)`: `x` de **0 a 255**, pensado para
    variables y para el ADC: el valor de un sensor va directo,
    `motor.duty_u8(sensor.read())`. Con variable, una subrutina
    del compilador lo escala a `CCPRxL` (el PIC16 no multiplica
    ni divide: es multiplicación por sumas y desplazamientos más
    división entre 255 por restas, hasta ~2.5 ms en el peor caso;
    tenlo en cuenta en lazos muy apretados). 0 apaga y 255 es
    encendido total, exactos. `duty_u16(variable_u8)` escala
    igual: la variable es una fracción de 0 a 255 del total.
    `duty_u8` con un valor `u16` es error que apunta a
    `duty_u16(...)`. Un literal `duty_u8` usa el mismo mapeo que la
    variable, para que un valor signifique lo mismo de las dos
    formas.
  - Duty inicial en el constructor: `duty_u16=` o `duty_u8=`
    (uno solo). Sin duty inicial, arranca en 0 %.
- `motor.freq()` lee la frecuencia real: cabe en una variable
  `u8` solo si es de 255 Hz o menos; arriba de eso asígnala a
  una `u16` (`f = u16(motor.freq())`) o es error que te dice
  cuántos Hz son (ya los sabes al compilar).
  Cambiar la frecuencia después no se vale: es fija desde el
  constructor, porque Timer2 es compartido.
- `motor.deinit()` apaga el módulo CCP y deja el pin como
  entrada, para que deje de manejar lo que tenga conectado.
  Volver a llamar `duty_u8`/`duty_u16` lo rearranca.
- **Hardware**: el pin del PIC no puede alimentar un motor.
  Para motor DC usa transistor (con diodo en paralelo al motor
  para el pico inductivo) o un driver; para un LED, su
  resistencia de siempre, y el PWM se ve como brillo.

### Tiempo: `time.sleep`

```python
import time                  # o: from time import sleep, sleep_ms
time.sleep(0.5)              # segundos, acepta fracciones
time.sleep_ms(20)            # milisegundos enteros
time.sleep_us(5000)          # microsegundos, mínimo 1000 (resolución 1 ms)
```

Con variable también funciona: `time.sleep_ms(x)` espera `x`
milisegundos y `time.sleep(x)` espera `x` segundos (por dentro es un
lazo con un contador oculto). Si `x` es `u16`, el lazo cuenta en
16 bits: `time.sleep_ms(espera)` con `espera = 1500` espera
segundo y medio. El delay es **aproximado**: asume cristal
de 4 MHz y un lazo `DECFSZ` calibrado a ojo (~1.004 ms por cada ms
pedido). Con otro cristal el tiempo escala en proporción. Un sleep
literal de más de 60 segundos es error: usa un lazo.

### Variables y expresiones

- Asignación normal: `x = 5`, `x += 1`, `x -= 1`, `x *= 3`. La
  primera asignación declara la variable. Por defecto es **`u8`**
  (0–255), un byte en la RAM del banco 0 desde `0x20`, y desborda
  en silencio como el hardware (255 + 1 = 0). Un literal mayor
  que 255 declara una variable **`u16`** (0–65535, dos bytes);
  ver la sección siguiente.
- Operadores `+` y `-` entre expresiones, con paréntesis y la
  precedencia de Python. Literales en decimal, `0x` hex, `0b`
  binario, `0o` octal y con `_` (`1_000`).
- Las expresiones de puros literales se pliegan exactas al compilar:
  `x = 10 // 3` vale 3 y `x = 200 + 100 - 100` vale 200. Si el
  resultado pasa de 255, la variable nace `u16`: `x = 300` y
  `x = 200 + 100` declaran un `u16` que vale 300. Pasado 65535
  (`x = 65536`) sí es error.
- **Multiplicación**: el PIC16 no tiene instrucción de multiplicar.
  `x * 3` (variable por constante chica, 0–16) se convierte en sumas
  repetidas; `x * y` es error claro. **División/módulo** de variables
  tampoco hay (`x // 2` es error); entre literales sí se pliega.
- Comparaciones `==`, `!=`, `<`, `>`, `<=`, `>=` en condiciones.
  `True`/`False`, `not`, y condición pelona: `if boton.value():` e
  `if x:` significan «distinto de cero». **`and`/`or`** en
  condiciones de `if`/`elif`/`while`, con la precedencia de Python
  (`not` > `and` > `or`), paréntesis para agrupar y
  **cortocircuito** de verdad: en `x == 1 and boton.value()` el pin
  solo se lee si `x` vale 1, y en `x == 1 or marca()` la función
  solo se llama si `x` no vale 1. Como **valor** no se vale
  (`x = a and b` es error: en Python eso devuelve un operando, no
  un booleano; asigna dentro de un `if`). Sin comparaciones
  encadenadas (`0 < x < 5`).
- Los floats solo existen dentro de `time.sleep(...)`. Sin dicts:
  cada variable es un `u8` o un `u16`, salvo listas, tuplas y
  strings de tamaño fijo (ver abajo). Sin `print()` todavía: el PIC no
  tiene consola (mira un LED); los strings quedan listos para
  cuando exista UART.

### Enteros de 16 bits: `u16`

```python
contador = 1000          # literal > 255: nace u16 (0..65535)
total = u16(0)           # forzar el ancho desde el inicio
espera: u16 = 1500       # anotación, también se vale

contador += 1
if contador >= 1000:
    contador = 0

valor = sensor.read_u16()   # ADC completo: 0..1023
bajo = u8(contador)         # conversión explícita: byte bajo
```

- **Declaración.** Una variable es `u16` si su primera asignación
  es un literal (o expresión de literales) mayor que 255,
  `u16(valor)`, una anotación `x: u16 = 0` / `x: u16` (empieza
  en 0), el resultado de `sensor.read_u16()`, otra variable
  `u16`, una función que regresa `u16` o una constante de módulo
  mayor que 255. Ocupa **dos bytes contiguos** del banco 0
  (bajo primero); si no caben junto a las demás variables, el
  error lo dice. El rango es **0 a 65535**: un literal fuera de
  rango (`x = 65536`, `u16(-1)`) es error claro. No hay signo:
  la resta envuelve, `0 - 1` es 65535 y `65535 + 1` es 0, igual
  que el `u8` envuelve en 255.
- **Operaciones.** `+`, `-`, `+=`, `-=`, `*=` y multiplicación
  por constante chica (`contador * 3`, 0–16, sumas repetidas con
  acarreo) funcionan en 16 bits, mezclando `u8` y literales con
  **promoción**: `contador + x` con `x` `u8` calcula en `u16`.
  Multiplicar dos variables y dividir siguen sin existir, con
  el mismo error claro de siempre. Las comparaciones
  `== != < > <= >=` comparan primero el byte alto y luego el
  bajo, también con promoción (`contador > 255`, `255 <
  contador`), y la condición pelona funciona (`if contador:`,
  `if not contador:`). En `and`/`or` se combina igual que un
  `u8`, con cortocircuito.
- **Conversión.** Un valor `u8` se asigna a una variable `u16`
  promoviendo solo (`total = x`). Al revés **nunca en silencio**:
  asignar un `u16` a una variable `u8` ya declarada, pasarlo a
  un parámetro `u8`, guardarlo en una lista o usarlo donde va
  un `u8` es error que sugiere la salida: convertir con
  `u8(contador)` (se queda el byte bajo, 1000 → 232) o declarar
  la variable `u16` desde el inicio. `u8(300)` también envuelve
  al compilar: vale 44.
- **`for` grande.** `for i in range(1000):` hace la variable del
  lazo `u16` y cuenta hasta 999; `range(900, 1000)` también, y
  el límite puede ser una variable `u16`. Una variable `u8` ya
  declarada no puede ser el contador de un rango `u16` (error
  claro; usa un nombre nuevo). `range(256)` sigue siendo el
  lazo `u8` de siempre que sale al envolver, y `range(65536)`
  es error: el fin exclusivo no cabe, cuenta con un `while`.
  Los lazos `u16` anidados guardan su límite en dos ranuras, así
  que en el código principal caben 4 niveles `u16` anidados
  (2 dentro de una función), mezclables con lazos `u8`.
- **Funciones.** Un parámetro `u16` se anota:
  `def doble(n: u16) -> u16:`. El retorno se puede anotar
  (`-> u16`) o se **infiere**: si un `return` devuelve algo
  obviamente `u16` (literal grande, `u16(...)`,
  `sensor.read_u16()`, una global/parámetro/local `u16` o la
  llamada a otra función `u16`), la función regresa `u16` sin
  anotar. Un argumento `u8` promueve al parámetro `u16`; un
  argumento `u16` a un parámetro `u8` es error. El retorno
  `u16` viaja con el byte bajo en W y el alto en una ranura
  dedicada (`__ret_hi`).
- **Clases y librerías.** Un campo puede ser `u16`:
  `self.total = 5000`, `self.total = u16(0)`,
  `self.total = inicio` con `inicio: u16`, o pasar un valor
  `u16` al constructor. Cada instancia reserva sus dos bytes y
  los métodos lo leen, incrementan y regresan como cualquier
  `u16`. En una librería, una constante en MAYÚSCULAS mayor que
  255 (`LIMITE = 1000`) se sustituye como literal y declara
  `u16` donde se asigna; una variable de módulo en minúsculas
  (`limites.contador = u16(0)`) reserva sus dos bytes.
- **Hardware.** `sensor.read_u16()` regresa los **10 bits** del
  ADC (0–1023): reconstruye el valor desde `ADRESH`/`ADRESL`
  sin cambiar la configuración de `.read()`, así que mezclar
  ambas lecturas en un programa es seguro.
  `motor.duty_u16(nivel)` con variable `u16` escala el rango
  completo con resolución de 256 niveles en ejecución (el
  literal sí usa los 10 bits). `time.sleep_ms(espera)` con
  `espera` `u16` espera hasta 65535 ms.
- **Límites.** Las listas y tuplas siguen guardando elementos
  `u8`: **no hay listas de `u16`** (guardar un `u16` en una
  lista es error; usa dos listas, byte bajo y alto, o una
  variable `u16`). El índice de una lista es `u8`
  (`datos[u8(i)]` si `i` es `u16`). El desempaquetado
  (`a, b = ...`) mueve valores `u8`; asigna el `u16` en su
  propia línea. Sin `u32`, sin signo y sin floats: 16 bits es
  el techo por ahora.

Ejemplo en `examples/u16.py` (potenciómetro en RA0 con
`read_u16()` y umbral 512, contador de muestras hasta 1000,
163 palabras), también en el selector del IDE.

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

- `for` acepta `range(n)`, `range(a, b)`, una lista/tupla
  (`for v in datos:`) o un string (`for c in mensaje:`, códigos),
  contando de 1 en 1
  (el `range` con paso distinto de 1 es error). `range(256)`
  (o `range(a, 256)`) es el lazo `u8` que recorre 0..255 y sale
  cuando el contador envuelve a 0, justo para rampas de duty o
  brillo; un fin mayor (`range(1000)`) hace el contador `u16`
  (ver la sección de 16 bits). El límite se evalúa
  **una sola vez** antes del lazo. Se pueden anidar `for` con
  variables distintas (hasta 8 niveles `u8` en el código
  principal, 4 dentro de una función; cada nivel `u16` ocupa
  dos de esas ranuras); reusar la variable del lazo que envuelve
  es error.
- **`break`** sale del lazo más interno y **`continue`** salta a la
  siguiente vuelta: en `while` reevalúa la condición y en `for`
  primero incrementa el contador y luego reevalúa (si no, el lazo
  nunca avanzaría). Fuera de un lazo son error con línea, y dentro
  de un `def` solo afectan a los lazos de esa función, nunca al
  lazo de quien la llama, igual que en Python.
- `def nombre(param1, param2):` con `return expr` o `return` a secas
  (devuelve 0, igual que llegar al final del cuerpo). Las definiciones
  van solo en el nivel superior, pero pueden estar antes o después
  del código que las llama. Sin valores por defecto ni `*args`.
  Los parámetros son ranuras privadas de cada función, `u8` por
  defecto o `u16` con anotación (`def doble(n: u16) -> u16:`; el
  retorno `u16` también se infiere, ver la sección de 16 bits).
  Un parámetro puede llamarse igual que una global: dentro gana
  el parámetro. El valor de retorno `u8` viaja en el registro W
  (el `u16` lleva además el byte alto en `__ret_hi`) y se puede
  usar en expresiones: `parpadeo(doble(2))`.
- **Sin recursión**, directa ni mutua: los parámetros viven en
  ranuras estáticas, así que una función no puede estar activa dos
  veces; el compilador reporta el ciclo (`f -> g -> f`).
- Alcance plano: las variables son globales.
  Una asignación dentro de una función a un nombre nuevo crea una
  global que se reinicializa en cada llamada; asignar a una global
  existente la modifica. Solo los parámetros son privados. Si un
  lazo principal llama a una función, no reutilices el nombre de su
  contador dentro de la función.
- Imports integrados: `machine` (con `Pin`, `ADC` y `PWM`) y `time`
  (con `sleep`, `sleep_ms`, `sleep_us`), en el nivel superior y con
  alias si quieres (`import time as t`, `from machine import Pin as P`).
  Tus propios módulos y librerías van en la sección siguiente.

Los errores de compilación traen archivo y número de línea y dicen qué hacer:
indentación que no cuadra, pin inválido, método desconocido, variable
no definida, escribir un pin de entrada, literal que no cabe en
`u16`, un `u16` donde va un `u8`, import que no existe, etc.

### Imports, librerías y paquetes

Tu programa puede vivir en varios archivos `.py` y crear tus
propias librerías. Todo se compila junto a **un solo `.hex`**:

```python
# utilidades.py  (junto a main.py)
from machine import Pin
import time

ESPERA = 150
led = Pin("RD0", Pin.OUT)
cuenta = 0

def pulso():
    cuenta += 1
    led.on()
    time.sleep_ms(ESPERA)
    led.off()
    return cuenta
```

```python
# main.py
import utilidades
from utilidades import ESPERA, pulso as latido
import leds            # librería estándar, lib/leds.py

leds.parpadear(3)
while True:
    latido()
    if utilidades.cuenta >= 10:
        utilidades.cuenta = 0
```

Formas soportadas: `import modulo`, `import paquete.modulo`,
`import modulo as alias`, `from modulo import funcion, CONSTANTE`,
`from paquete.modulo import funcion as alias` y
`from modulo import *` (error claro si un nombre choca con algo
que ya definiste). Los imports van en el nivel superior.

Cómo se encuentra cada módulo, en orden:

1. La carpeta del archivo principal: `utilidades.py` junto a
   `main.py`, o `paquete/modulo.py` para `import paquete.modulo`.
   El `__init__.py` de un paquete es **opcional**: una carpeta sin
   él funciona como paquete (namespace), y si lo tiene, su código
   corre como el del módulo y sus nombres se importan con
   `from paquete import nombre`.
2. Carpetas `lib/`: junto al archivo principal, en la carpeta
   actual y junto al ejecutable de micropyc. Ahí vive la librería
   estándar del proyecto.
3. La librería estándar **embebida** en el compilador
   (`lib/leds.py`: dos LEDs en RB0/RB1 con `parpadear`,
   `alternar` y `apagar_todo`), que es la que ve el IDE.

Semántica, pensada para el PIC:

- El código de nivel superior de cada módulo importado corre
  **una vez al inicio**, en orden de dependencias, antes del
  `main` (configurar pines en la librería funciona).
- Solo se incluye el código **alcanzable**: una función de
  librería que nadie llama no ocupa flash.
- Las constantes de módulo en **MAYÚSCULAS** (`ESPERA = 150`,
  `SALUDO = "hola"`) se sustituyen al compilar y no ocupan RAM. Las variables de
  módulo en minúsculas son globales propias del módulo: se leen
  y escriben calificadas (`utilidades.cuenta = 0`) o importadas
  por nombre.
- Cada módulo tiene su propio espacio de nombres: dos librerías
  pueden tener su `led` y su `cuenta` sin pisarse. Asignar a un
  nombre importado es error (asigna a `modulo.variable`).
- Ciclos de import (`a` importa `b`, `b` importa `a`) son error
  con la cadena completa. Módulo o nombre no encontrado también,
  con archivo y línea y la lista de nombres que sí existen.
- Sin imports relativos (`from . import x`): importa por nombre.
- En el IDE, `import leds` funciona (librería embebida); importar
  un archivo tuyo desde el editor da error claro, porque el IDE
  compila texto sin carpeta: para programas de varios archivos
  usa el CLI `micropyc main.py`.

Ejemplo completo en `examples/librerias/` (`main.py` +
`utilidades.py` local + `lib/leds.py`, 100 palabras).

### Clases

Clases con instancias **estáticas**: cada objeto se crea una vez
en el nivel superior, reserva sus campos en RAM y sus métodos se
compilan como funciones propias de esa instancia. No hay objetos
dinámicos en el PIC; la clase es una plantilla en tiempo de
compilación.

```python
from machine import Pin
import time

class Led:
    def __init__(self, pin):
        self.pin = pin        # campo Pin de verdad
        self.estado = 0       # campo u8
        self.veces = 0

    def alternar(self):
        if self.estado:
            self.pin.off()
            self.estado = 0
        else:
            self.pin.on()
            self.estado = 1
        self.veces += 1

rojo = Led(Pin("RB0", Pin.OUT))
verde = Led(Pin("RB1", Pin.OUT))

while True:
    rojo.alternar()
    if rojo.veces >= 10:
        verde.alternar()
        rojo.veces = 0
    time.sleep_ms(250)
```

- `__init__(self, ...)` es opcional; los campos nacen de las
  asignaciones `self.campo = ...` en cualquier método y empiezan
  en 0 si `__init__` no los toca.
- Un campo puede guardar un **Pin, ADC o PWM**: pásalo al crear
  la instancia (`Led(Pin("RB0", Pin.OUT))`, guardado con
  `self.pin = pin`) o créalo dentro de `__init__`
  (`self.pin = Pin("RB0", Pin.OUT)`), y úsalo con
  `self.pin.on()`, `self.sensor.read()`, `self.motor.duty_u8(x)`.
- Métodos con parámetros y `return`, llamadas entre métodos con
  `self.otro()`, lectura/escritura de campos desde fuera
  (`rojo.veces`, `rojo.veces = 0`, `rojo.veces += 1`) y alias de
  instancia (`mismo = rojo` es el mismo objeto).
- Las clases también pueden vivir en una librería e importarse:
  `from cosas import Led`.
- Límites, todos con error claro: sin herencia
  (`class Led(Otro)` no se vale), sin clases anidadas, sin
  atributos de clase (los campos van en `__init__`), sin objetos
  como parámetros ni como valor de retorno, y las instancias se
  crean solo en el nivel superior. Cada campo `u8` de cada
  instancia ocupa un byte de los 64 del banco 0 (un campo `u16`,
  dos): si no caben, el error lo dice.

Ejemplo en `examples/clases.py` (clases `Led` y `Contador`, dos
instancias de Led independientes, 132 palabras), también en el
selector del IDE.



### Listas de tamaño fijo y tuplas

Listas y tuplas **de tamaño fijo**, decidido al compilar: cada
elemento es un `u8` y ocupa un byte del banco 0, contiguos. No
crecen ni se achican (no hay `append`/`pop`), pero una lista sí
cambia sus elementos por índice; una tupla es inmutable.

```python
from machine import ADC, Pin

sensor = ADC(Pin("RA0"))
datos = [1, 2, 3]          # lista de 3 elementos
punto = (10, 20)           # tupla inmutable
uno = (5,)                 # tupla de un elemento

i = 1
x = datos[i] + datos[-1]   # índice variable y desde el final
datos[i] = sensor.read()   # los elementos son expresiones u8
datos[0] += 1
n = len(datos)             # constante de compilación: 3

total = 0
for v in datos:            # recorre los elementos
    total += v
for j in range(len(datos)):
    total += datos[j]
for v in (4, 5, 6):        # también literales
    total += v

a, b = punto               # desempaquetado
a, b = b, a                # intercambio, como en Python
```

- El índice literal se valida al compilar (`datos[3]` con 3
  elementos es error, igual `datos[-4]`); `datos[-1]` es el último.
  El índice **variable no se revisa en tiempo de ejecución**: se
  suma a la dirección base y se accede con FSR/INDF, así que un
  índice fuera de rango lee o escribe otra dirección del banco 0
  (o del banco 1 si se pasa mucho). Recorre con
  `range(len(datos))` o `for v in datos:` para no salirte.
- Reasignar la lista entera se vale solo con el **mismo tamaño**
  (`datos = [9, 8, 7]`, y puede cambiar lista ↔ tupla).
  `otra = datos` crea un **alias**: es la misma RAM, mutar una se
  ve en la otra. Si `otra` ya era una lista del mismo tamaño,
  `otra = datos` **copia** elemento a elemento.
- En funciones: una lista de nivel superior se puede leer y mutar
  desde cualquier `def`, y una lista declarada dentro de un `def`
  es estática (se reinicializa cada vez que la asignación corre;
  el mismo nombre en dos funciones es la misma lista, como las
  demás variables). **No** se pueden pasar como parámetro ni
  regresar con `return`: error claro que sugiere dejarla en el
  nivel superior.
- Como campo de clase también: `self.valores = [0, 0, 0]` en
  `__init__`, y luego `self.valores[i]`, `obj.valores[1] = 8`,
  `len(obj.valores)`, `for v in obj.valores:`. Cada instancia
  reserva sus propios bytes.
- En librerías igual: `utilidades.valores[1]`,
  `utilidades.valores[0] = 9`, `len(utilidades.valores)`.
- Límites, todos con error claro: sin lista/tupla vacía (escribe
  `[0, 0, 0]`), sin anidar (`[[1], 2]` no), sin slices
  (`datos[1:3]` no), sin métodos que cambien el tamaño
  (`append`/`pop`/`insert`/`remove`/`extend`/`clear`/`sort`/
  `reverse` explican el tamaño fijo; `index`/`count` tampoco,
  se hacen con un `for`). Si los elementos no caben en los 64
  bytes del banco 0 junto a las demás variables, el error lo dice.

Ejemplo en `examples/listas.py` (secuencia de 4 LEDs desde una
lista de patrones, 93 palabras), también en el selector del IDE.

### Strings de tamaño fijo

Un string es una secuencia fija de **códigos `u8`**: un byte del
banco 0 por carácter, contiguos, sin byte terminador (el largo se
conoce al compilar en cada uso). Es inmutable como una tupla:
reasignar el string entero del mismo tamaño sí se vale, cambiar
un carácter no. Los caracteres son códigos ASCII/Latin-1 de un
byte (`ñ` vale 241), no UTF-8.

```python
comando = "on "           # mismo tamaño que "off"
mensaje = "ho" + "la"     # concatenación: "hola"
saludo = mensaje + "!"    # string nuevo, otro tamaño: "hola!"
eco = "ab" * 3            # repetición con cuenta literal
letra = chr(65)           # string de 1 carácter: "A"

n = len(mensaje)          # constante de compilación: 4
x = mensaje[0]            # código de 'h' (104)
y = mensaje[-1]           # código de 'a'
i = 1
z = mensaje[i]            # índice variable, con FSR/INDF

if comando == "on ":      # comparación carácter por carácter
    led.on()
elif comando != "off":
    led.off()

for c in saludo:          # recorre los códigos
    total += c

a, b = "xy"               # desempaquetado de códigos
grito = "hola".upper()    # upper/lower solo de literales
```

- Literales con comillas simples o dobles, adyacentes que se
  concatenan (`"ho" "la"`), y escapes `\n`, `\t`, `\r`, `\0`,
  `\\`, `\'`, `\"`, `\xNN`. Un carácter que no cabe en un byte
  es error claro que sugiere `\xNN`. Sin strings triples ni
  docstrings.
- `len(mensaje)`, `len("hola")` y `len("ho" + "la")` son
  constantes de compilación. El índice literal se valida al
  compilar y el **variable no se revisa en tiempo de ejecución**,
  igual que en listas: recorre con `range(len(mensaje))` o
  `for c in mensaje:` para no salirte. El string vacío `""`
  existe solo al compilar: `len` 0, no ocupa RAM, nunca es igual
  a uno no vacío y su `for` no da vueltas.
- Comparación solo `==` y `!=`, contra literal, otro string,
  concatenación o `chr(x)`, con cortocircuito en el primer
  carácter distinto; largos distintos se deciden al compilar.
  Sin orden lexicográfico (`<`/`>` son error: compara `len(...)`
  o códigos, `mensaje[0] < ord("m")`). `if mensaje:` es verdadero
  si no está vacío.
- Concatenación `+` entre strings (literal o variable) crea un
  string nuevo de largo conocido al compilar; `*` repite con
  cuenta literal. Como el tamaño de cada nombre es fijo,
  `mensaje += "la"` y reasignar un largo distinto son error:
  construye el string largo con otro nombre
  (`saludo = mensaje + "!"`).
- `ord("A")` da el código (también `ord(letra)` si mide 1) y
  `chr(x)` es el string de 1 carácter con código `x`; asignado a
  una variable `u8` que ya existe, `chr(x)` es simplemente el
  código `x`.
- `.upper()`/`.lower()` solo se pliegan sobre literales al
  compilar (`"hola".upper()`, `comando == "ON".lower()`). Los
  demás métodos (`split`, `strip`, `join`, `format`, `find`...)
  son error claro: no hay librería de strings en tiempo de
  ejecución. **Sin f-strings** por ahora (error que sugiere
  concatenar con `chr(x)`); llegarán con UART/`print` si hacen
  falta.
- En funciones: un string de nivel superior se lee y compara
  desde cualquier `def`, y uno declarado dentro de un `def` es
  estático, como las listas. No se pasa como parámetro ni se
  regresa con `return` (pasa un código: `mensaje[0]`).
- Como campo de clase: `self.nombre = "hola"` en `__init__`, o
  guardar un literal que llega como argumento
  (`roja = Tarjeta("roja")` con `self.nombre = nombre`); luego
  `obj.nombre == "roja"`, `len(obj.nombre)`, `for c in obj.nombre:`.
  Cada instancia reserva sus bytes.
- En librerías: una constante en MAYÚSCULAS
  (`SALUDO = "hola"`) se sustituye como literal en cada uso y no
  ocupa RAM; una variable de módulo en minúsculas
  (`textos.comando`) sí reserva sus bytes y se compara igual.
- Si los caracteres no caben en los 64 bytes del banco 0 junto a
  las demás variables, el error lo dice.

Ejemplo en `examples/strings.py` (comando simulado `"on "`/`"off"`
que enciende un LED y recorrido de `"hola!"` carácter por
carácter, 207 palabras), también en el selector del IDE.

### Qué genera cada construcción

| Escribes | Qué genera |
|---|---|
| `led = Pin("RB0", Pin.OUT)` | `BSF STATUS,RP0` + `BCF TRISB,0` + `BCF STATUS,RP0` |
| `boton = Pin("RB1", Pin.IN)` | idem con `BSF TRISB,1` |
| `led.on()` / `led.off()` | `BSF PORTB,0` / `BCF PORTB,0` |
| `boton.value()` | `MOVLW 0` / `BTFSC PORTB,1` / `MOVLW 1` |
| `sensor = ADC(Pin("RA0"))` | setup único al inicio: `ADCON1` (PCFG) + `TRISA,0` entrada + `ADON=1` |
| `sensor.read()` | `ADCON0` con canal + espera ~20 µs + `GO/DONE` + polling + `MOVF ADRESH,W` |
| `sensor.read_u16()` | igual + reconstruir 10 bits: `(ADRESH << 2) \| (ADRESL >> 6)`, byte alto `ADRESH >> 6` |
| `motor = PWM(Pin("RC2"), freq=1000)` | setup único: `PR2` + prescaler de Timer2, `CCP1CON` modo PWM, `TRISC,2` salida |
| `motor.duty_u16(32768)` | literal escalado a 10 bits: `CCPR1L` + bits bajos en `CCP1CON<5:4>` |
| `motor.duty_u8(i)` | `CALL __pwm_scale_u8` (escala 0..255 a `CCPR1L`) + `MOVWF CCPR1L` |
| `motor.duty_u16(nivel)` | redondear el `u16` al paso de 1/256 + `CALL __pwm_scale_u8` |
| `motor.deinit()` | `CLRF CCP1CON` + `TRISC,2` como entrada |
| `led.value(x)` | comparación + `BSF`/`BCF` |
| `time.sleep(0.5)` | `MOVLW 250` + `CALL __delay_ms`, dos veces |
| `time.sleep_ms(x)` | lazo `for` oculto con delay de 1 ms por vuelta |
| `x = 5` / `x += 1` | `MOVLW`/`ADDWF` + `MOVWF x` |
| `contador = 1000` | par temporal + `MOVWF contador` / `MOVWF contador+1` (2 bytes) |
| `contador += 1` | suma del byte bajo + `BTFSC STATUS,C` acarreo al byte alto |
| `if contador > 512:` | comparación del byte alto, luego el bajo, con banderas Z/C |
| `if x < 10:` | resta `SUBWF` + revisar banderas Z/C |
| `if a and b:` / `if a or b:` | saltos que se brincan el lado derecho (cortocircuito) |
| `for i in range(5):` | contador + límite guardado, prueba `i < fin` |
| `for i in range(1000):` | contador `u16` + límite en dos ranuras, prueba de 16 bits |
| `break` / `continue` | `GOTO` al fin del lazo / a la siguiente vuelta (en `for`, al `INCF`) |
| `def f(n): return n * 2` | subrutina tras el main, retorno en W |
| `def f(n: u16) -> u16:` | parámetro en dos ranuras, retorno bajo en W y alto en `__ret_hi` |
| `import utilidades` + `utilidades.pulso()` | init del módulo antes del main + `CALL` a su función calificada; lo no usado no se emite |
| `rojo = Led(Pin("RB0", Pin.OUT))` | campos `rojo__estado`/`rojo__veces` en RAM + `PinMode` + `CALL` a su `__init__` |
| `rojo.alternar()` | `CALL` a la función de método de esa instancia |
| `datos = [1, 2, 3]` | 3 bytes contiguos en banco 0, inicializados en orden |
| `datos[i]` (i variable) | `MOVF i,W` + `ADDLW base` + `MOVWF FSR` + `BCF STATUS,IRP` + `MOVF INDF,W` |
| `datos[i] = x` | dirección aparcada, valor evaluado, `MOVWF INDF` |
| `for v in datos:` | contador oculto 0..len-1 + `v = datos[contador]` por vuelta |
| `mensaje = "hola"` | 4 bytes contiguos en banco 0 con los códigos, sin terminador |
| `mensaje[i]` (i variable) | igual que `datos[i]`: FSR/INDF sobre la base del string |
| `comando == "on "` | comparación de códigos carácter por carácter, con cortocircuito |
| `saludo = mensaje + "!"` | copia de los códigos de `mensaje` + el literal, en RAM nueva |
| `for c in mensaje:` | contador oculto 0..len-1 + `c = mensaje[contador]` por vuelta |

### Ejemplos Python

- `examples/blink.py` — parpadeo en RB0 (25 palabras).
- `examples/button.py` — botón en RB1 enciende el LED de RB0, con
  `time.sleep_ms(20)` de antirrebote simple (31 palabras). Asume
  pull-down: lee 1 al presionar. Con pull-up es al revés y la
  condición sería `if not boton.value():`.
- `examples/counter.py` — cuenta de 0 a 10 y enciende RB1
  (31 palabras).
- `examples/sequence.py` — dos LEDs alternando con `if`/`else`
  (39 palabras).
- `examples/for.py` — parpadea RD0 cinco veces con `for` y se queda
  encendido (33 palabras).
- `examples/funciones.py` — `def` con parámetros y retorno,
  `for i in range(veces)` y `return n * 2` (55 palabras).
- `examples/busqueda.py` — espera el botón con límite de tiempo:
  `break` al presionarlo, `continue` salta dos vueltas y
  condiciones con `and`/`or` (92 palabras).
- `examples/sensor.py` — potenciómetro o LDR en RA0 con
  `ADC(Pin("RA0"))`: barra de 4 LEDs en RB0–RB3 según el valor
  leído (100 palabras).
- `examples/motor.py` — potenciómetro en RA0 controla un motor
  DC (o el brillo de un LED) con PWM en RC2 a 1000 Hz: el valor
  del ADC va directo a `duty_u8` (103 palabras).
- `examples/clases.py` — clases `Led` (campo Pin) y `Contador`,
  dos instancias independientes (132 palabras).
- `examples/listas.py` — secuencia de 4 LEDs desde una lista de
  patrones con `range(len(patrones))` e índice variable
  (93 palabras).
- `examples/strings.py` — strings de tamaño fijo: comando
  simulado `"on "`/`"off"` comparado completo y recorrido de
  `"hola!"` carácter por carácter (207 palabras).
- `examples/u16.py` — enteros de 16 bits: potenciómetro en RA0
  con `read_u16()` y umbral 512, contador de muestras hasta
  1000 con latido en RB1 (163 palabras).
- `examples/librerias/main.py` — imports: librería local
  `utilidades.py` junto al main más la estándar `lib/leds.py`,
  constantes de módulo y función no usada excluida (100 palabras).
  Compila con `micropyc examples/librerias/main.py`.

## El IDE

También hay una carcasa de IDE local (**micropyc-ide**), sin
dependencias y sin internet: un segundo binario que sirve una página
de editor desde tu propia máquina.

```sh
cargo run --bin micropyc-ide
```

Y abres <http://127.0.0.1:7878> en el navegador. Al arrancar imprime
`micropyc IDE listo en http://127.0.0.1:7878`; si el puerto ya está ocupado, lo
dice con un error claro. Para detenerlo, `Ctrl+C` en la terminal.

Lo que trae la página (tema oscuro, todo incrustado en el binario, sin
CDN):

- Editor con números de línea y resaltado de sintaxis Python:
  palabras clave (`def`, `while`, `Pin`, `ADC`, `PWM`, `time`...), strings,
  comentarios `#`, números y pines `RB0`–`RD7`. `Tab` inserta 4
  espacios.
- Selector de ejemplos: blink, button, counter, sequence, for,
  funciones, busqueda, sensor, motor, clases, listas, strings
  y u16, todos `.py`. Al abrir arranca con `blink.py`. Los ejemplos son puntos de partida de solo lectura: al
  cargarlos el archivo queda como «blink.py (ejemplo)» y **Guardar**
  te pide un nombre, para guardar tu copia sin tocar el ejemplo.
- **Compilar** (o `Ctrl+Enter`) compila el código Python. Muestra el
  `.asm` y el `.hex` en pestañas y cuántas palabras salieron
  («Compilado: 25 palabras»). Si hay error, lo muestra con su número
  de línea y te lleva a esa línea del editor.
- **Archivos en `proyectos/`**: tus programas se guardan en la carpeta
  `proyectos/` junto a donde corre el servidor (se crea sola al
  arrancar). **Nuevo** limpia el editor con una plantilla Python,
  **Guardar** (o `Ctrl+S`) escribe el archivo ahí — si es «sin título»
  o un ejemplo, primero te pide el nombre (sugiere `programa.py`) —,
  **Guardar como** siempre pide nombre, y la lista **Archivos** con el
  botón **Abrir** carga cualquier `.py` de la carpeta. El nombre actual se ve en la
  barra superior, con un ● cuando hay cambios sin guardar; abrir otro
  archivo, cargar un ejemplo o dar **Nuevo** con cambios pendientes
  te pide confirmación antes de descartarlos. Los nombres solo pueden
  llevar letras, números, `.`, `_` y `-`, y deben terminar en `.py`:
  nada de rutas, para que ningún archivo salga de `proyectos/`.
- Botón **Descargar .hex**: baja el último HEX compilado como
  `programa.hex`, listo para grabar con tu programador.

Por debajo es HTTP/1.1 hecho a mano sobre `std::net::TcpListener`
(`src/bin/micropyc-ide.rs`, la página vive en `assets/ide.html` y se incrusta
con `include_str!`): `GET /` sirve el editor, `POST /compile` recibe
el código fuente y responde JSON, `GET /files` lista los `.py` de
`proyectos/`, y `GET`/`POST /file?name=x.py` lee y escribe un
programa de esa carpeta (con el nombre validado de forma estricta).
Atiende una petición a la vez, que para un solo usuario local sobra.

## Detalles que vale la pena mirar en el código

- **`src/python.rs`** — el frontend Python: un lexer que genera
  tokens `INDENT`/`DEDENT`/`NEWLINE` como el de CPython (las líneas
  en blanco y de comentario no afectan la indentación, y dentro de
  paréntesis se puede partir una línea), un parser descendente
  recursivo con la precedencia de Python, y una traducción semántica
  al AST: `led.value(x)` se vuelve un `if`, `x * 3` se
  vuelve sumas repetidas, `time.sleep_ms(x)` se vuelve un `for`
  oculto, y todo lo que no cabe en el PIC es un error con línea y
  explicación, no un silencio. Ahí mismo viven el sistema de
  módulos (carga recursiva de imports, nombres calificados por
  módulo, poda de funciones de librería no alcanzables) y el
  desazucarado de clases (instancias estáticas a variables y
  funciones por instancia).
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
  `print`, dicts ni floats (salvo en `time.sleep`). Es un
  subconjunto de Python con forma de MicroPython que compila a
  `.hex`. Las clases son plantillas estáticas: sin herencia, sin
  objetos dinámicos ni como parámetros/retorno, instancias solo
  en el nivel superior. Las listas/tuplas/strings son de tamaño
  fijo (sin `append` ni `+=` que crezca), no se pasan como
  parámetro ni se regresan, y el índice variable no se revisa en
  tiempo de ejecución. Los strings no tienen métodos de runtime
  ni f-strings; `upper`/`lower` solo se pliegan en literales.
- Enteros `u8` y `u16` sin signo (sin `u32` ni floats); digital
  solo en puertos B, C y D (A/E son las entradas ADC, con la
  salvedad del PCFG de arriba) y sin interrupciones.
  El ADC regresa 0–255 con `read()` y 0–1023 con `read_u16()`;
  su referencia es siempre VDD/VSS, sin voltaje de referencia
  externo. Las listas/tuplas guardan elementos `u8`, no `u16`.
  Los `for` se anidan hasta 8 niveles `u8` en el código
  principal y 4 dentro de una función (cada nivel `u16` ocupa
  dos ranuras de límite).
- Multiplicación solo por constante chica (0–16) sobre una variable;
  división/módulo de variables no hay. `and`/`or` solo en
  condiciones, no como valor. Sin recursión.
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

1. **UART / `print` por serial**: que el PIC hable por el puerto
   serie para depurar valores sin mirar LEDs.
2. **Multiplicación completa** `x * y` por sumas repetidas en una
   subrutina del compilador, para sentir por qué los PIC chicos no
   traen instrucción de multiplicar.
3. **Servo a 50 Hz**: pulso por software o con Timer1, ya que
   Timer2/PWM no baja de ~244 Hz.
4. ~~**Ponerle nombre** al proyecto y al IDE~~ — hecho el 2026-12-24:
   **micropyc** y **micropyc-ide**.
5. ~~**`break`/`continue` y `and`/`or`**~~ — hecho el 2026-12-24:
   cortocircuito real en el código generado y `continue` en `for`
   incrementando el contador antes de reevaluar.
6. ~~**ADC**: leer sensores analógicos~~ — hecho el 2026-12-24:
   `ADC(Pin("RA0"))`, `read()` de 0 a 255, setup único con PCFG
   según los canales usados y ejemplo `sensor.py`.
7. ~~**PWM**: velocidad de motor DC con el módulo CCP~~ — hecho el
   2026-12-24: `PWM(Pin("RC2"), freq=1000)`, `duty_u16` literal a
   10 bits, `duty_u8` variable escalado por subrutina, dos canales
   compartiendo Timer2 y ejemplo `motor.py` (ADC → PWM).
8. ~~**Imports, librerías y clases**~~ — hecho el 2026-12-25:
   módulos y paquetes propios con alias e `import *`, librería
   estándar en `lib/` (embebida para el IDE), poda de código no
   usado, y clases con instancias estáticas y campos Pin/ADC/PWM.
9. ~~**Listas de tamaño fijo y tuplas**~~ — hecho el 2026-12-25:
   literales, índice literal/variable/negativo con FSR/INDF,
   `len()`, `for x in datos:`, desempaquetado, alias/copia,
   campos de clase y listas en librerías; ejemplo `listas.py`.
10. ~~**Strings de tamaño fijo**~~ — hecho el 2026-12-25:
    literales con escapes, `len`/índice/`for` sobre códigos,
    `==`/`!=` carácter por carácter, concatenación y repetición
    de largo conocido, `ord`/`chr`, `upper`/`lower` de literales,
    campos de clase y constantes de módulo; ejemplo
    `strings.py`. Listos para UART/`print` cuando exista.
11. ~~**Enteros de 16 bits (`u16`)**~~ — hecho el 2026-12-25:
    declaración por literal mayor que 255, `u16(...)` y
    anotaciones, aritmética con acarreo/préstamo y envoltura,
    comparaciones con promoción, conversión explícita
    `u8(...)`, `range(1000)`, parámetros/retorno y campos de
    clase `u16`, constantes de módulo, `read_u16()` de 10 bits,
    `duty_u16` con variable y `sleep_ms` con `u16`; ejemplo
    `u16.py`. Sin listas de `u16` por ahora.
