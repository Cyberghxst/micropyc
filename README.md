# pic-compiler

Un lenguaje chiquito, propio, que compila directo a código máquina de
**PIC16F877A** (palabras de instrucción de 14 bits) y produce un archivo
**Intel HEX** listo para grabar. Sin herramientas externas: no usa gpasm
ni SDCC, el ensamblador/codificador está construido dentro del proyecto.

La sintaxis es estilo **BDFD** (Bot Designer For Discord), la misma idea
de BDJS y aoi.js: todo es una llamada `$funcion[campo;campo]`, sin
operadores infijos y sin ceremonia. Está escrito en Rust, sin
dependencias (solo `std`), para aprender compiladores y Rust al mismo
tiempo. El pipeline es el clásico:

```
lexer -> parser -> AST -> codegen -> Intel HEX
```

## Cómo correrlo

```sh
cargo run -- examples/blink.pic
cargo test
```

Compilar un archivo genera dos salidas **junto al archivo fuente**:

- `blink.asm` — listado legible: dirección, palabra codificada,
  etiquetas y mnemónicos, para que veas exactamente qué generó tu código.
- `blink.hex` — Intel HEX con checksums y la palabra de configuración
  en `0x2007`, listo para tu programador.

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

- Editor con números de línea y resaltado de sintaxis: funciones
  `$...`, números, comentarios `//`, pines `RB0`–`RB7`, `RC0`–`RC7`
  y `RD0`–`RD7`, y palabras como `output`/`input`/`true`/`false`.
  `Tab` inserta dos espacios.
- Selector de ejemplos: blink, counter, sequence, button, for y
  funciones, cargados al editor. Los ejemplos son puntos de partida
  de solo lectura: al
  cargarlos el archivo queda como «blink.pic (ejemplo)» y **Guardar**
  te pide un nombre, para guardar tu copia sin tocar el ejemplo.
- **Archivos en `proyectos/`**: tus programas se guardan en la carpeta
  `proyectos/` junto a donde corre el servidor (se crea sola al
  arrancar). **Nuevo** limpia el editor con una plantilla chiquita,
  **Guardar** (o `Ctrl+S`) escribe el `.pic` ahí — si es «sin título»
  o un ejemplo, primero te pide el nombre —, **Guardar como** siempre
  pide nombre, y la lista **Archivos** con el botón **Abrir** carga
  cualquier `.pic` de la carpeta. El nombre actual se ve en la barra
  superior, con un ● cuando hay cambios sin guardar; abrir otro
  archivo, cargar un ejemplo o dar **Nuevo** con cambios pendientes
  te pide confirmación antes de descartarlos. Los nombres solo pueden
  llevar letras, números, `.`, `_` y `-`, y deben terminar en `.pic`:
  nada de rutas, para que ningún archivo salga de `proyectos/`.
- Botón **Compilar** (o `Ctrl+Enter`): manda el código al servidor
  local, que compila con el mismo pipeline de la CLI. Si compila,
  muestra el `.asm` y el `.hex` en pestañas y cuántas palabras salieron
  («Compilado: 25 palabras»). Si hay error, lo muestra con su número de
  línea y te lleva a esa línea del editor.
- Botón **Descargar .hex**: baja el último HEX compilado como
  `programa.hex`, listo para grabar con tu programador.

Por debajo es HTTP/1.1 hecho a mano sobre `std::net::TcpListener`
(`src/bin/ide.rs`, la página vive en `assets/ide.html` y se incrusta
con `include_str!`): `GET /` sirve el editor, `POST /compile` recibe
el código fuente y responde JSON, `GET /files` lista los `.pic` de
`proyectos/`, y `GET`/`POST /file?name=x.pic` lee y escribe un
programa de esa carpeta (con el nombre validado de forma estricta).
Atiende una petición a la vez, que para un solo usuario local sobra.

## El lenguaje

No hay `fn main()` ni llaves: las instrucciones de nivel superior corren
en orden desde el reset, y si el programa se acaba, el PIC se queda
detenido en un lazo. Los campos se separan con `;` y las instrucciones
con espacios o saltos de línea. Los bloques se anidan con corchetes:
un `;` dentro de un `$if[...]` anidado no parte los campos del
`$while[...]` que lo contiene.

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
  pin. Los pines disponibles son los de los puertos B, C y D:

  | Puerto | Pines     | PORTx  | TRISx  |
  |--------|-----------|--------|--------|
  | B      | RB0–RB7   | `0x06` | `0x86` |
  | C      | RC0–RC7   | `0x07` | `0x87` |
  | D      | RD0–RD7   | `0x08` | `0x88` |

  Ojo: en el 16F877A varios pines de PORTC comparten función con
  periféricos (USART en RC6/RC7, I2C en RC3/RC4, etc.); como E/S
  digital simple funcionan mientras no actives esos periféricos.
  PORTA y PORTE no están todavía: van ligados al ADC y al puerto
  esclavo paralelo, y necesitan configuración extra.
- `$setPin[RD0;1]` / `$setPin[RB0;0]` — escribir un pin (solo 0 o 1).
- `$getPin[RB1]` — leer un pin como expresión: vale 0 o 1, y se puede
  usar donde vaya una expresión: en condiciones
  (`$if[$getPin[RB1]==1;...]`), en `$let[boton;$getPin[RB1]]`, dentro
  de `$sum[...]` y demás. Genera `MOVLW 0` / `BTFSC PORTB,1` /
  `MOVLW 1`: si el pin está en 0, el `BTFSC` se salta el `MOVLW 1`.
- `$delay[500]` — espera aproximada en milisegundos (ver límites).
- `$let[x;5]` — declarar una variable `u8` con valor inicial.
  Vive en la RAM del banco 0 desde `0x20`.
- `$set[x;expr]` — asignar. `$get[x]` — leer la variable dentro de
  una expresión.
- `$sum[a;b]` y `$sub[a;b]` — suma y resta; los operandos son
  expresiones y se pueden anidar:
  `$let[c;$sub[$sum[$get[a];$get[b]];3]]`.
  Todo es `u8`, así que desborda en silencio (255 + 1 = 0), como en
  el hardware real.
- `$if[cond;...;...]` — el tercer campo (el "else") es opcional.
- `$while[cond;...]` — repite mientras la condición se cumpla.
- `$for[i;inicio;fin;...]` — lazo contador: `i` empieza en `inicio`,
  el cuerpo corre mientras `i < fin` (el `fin` es **exclusivo**: con
  `$for[i;0;5;...]` el cuerpo corre 5 veces, con `i` valiendo
  0, 1, 2, 3, 4) y `i` suma 1 al final de cada vuelta. Si `i` es una
  variable nueva se declara sola; si ya la declaraste con `$let`, se
  reutiliza. El `fin` se evalúa **una sola vez**, antes de que el
  lazo empiece, así que cambiar variables dentro del cuerpo no mueve
  la meta. Si `inicio >= fin`, el cuerpo no corre ni una vez. Se
  pueden anidar `$for` con variables distintas; reusar la variable
  del lazo que lo envuelve es error de compilación.
- `$fn[nombre;param1;param2;...]` — definir una función propia.
  El primer campo es el nombre, el último es el cuerpo y los de en
  medio son los parámetros (puede no haber ninguno:
  `$fn[saluda;...]`). Las definiciones van solo en el nivel
  superior, pero pueden estar antes o después del código que las
  llama: el programa principal se salta las definiciones donde
  estén, y los cuerpos se emiten después del código principal.
- `$call[nombre;arg1;arg2]` — llamar una función. Como instrucción
  descarta el valor de retorno; como expresión vale lo que la
  función devuelva, y se puede usar en `$let`, `$set`, condiciones
  y dentro de `$sum`/`$sub`, incluso como argumento de otra llamada:
  `$call[parpadeo;$call[doble;2]]`. Los argumentos se evalúan de
  izquierda a derecha y se guardan en los parámetros de la función,
  que son ranuras `u8` privadas de cada función (un parámetro puede
  llamarse igual que una variable global: dentro de la función gana
  el parámetro, y fuera no se ve).
- `$return[expr]` — salir de la función devolviendo un valor (viaja
  en el registro W). `$return[]`, o llegar al final del cuerpo sin
  `$return`, devuelve 0.
- La condición es `true`, `false`, o una comparación entre expresiones:
  `==`, `!=`, `<`, `>`, `<=`, `>=`. Por ejemplo `$get[x]<10`.
- Comentarios con `//`. Literales en decimal, `0x` hex y `0b` binario.
- Los espacios alrededor de campos, `;` y comparaciones no importan:
  `$while [ $get[x] < 10 ; ... ]` funciona igual.

Los errores de compilación traen número de línea: función desconocida,
número de campos incorrecto, corchete sin cerrar, variable no declarada
o redeclarada, pin inválido y literales que no caben en `u8`.

### Ejemplos

- `examples/blink.pic` — el parpadeo de arriba (25 palabras).
- `examples/counter.pic` — cuenta de 0 a 10 y enciende RB1:

```text
$pinMode[RB1;output]
$let[x;0]
$while[$get[x]<10;
  $set[x;$sum[$get[x];1]]
  $delay[200]
]
$setPin[RB1;1]
```

- `examples/sequence.pic` — dos LEDs alternando, con un `$if` dentro
  de un `$while` y una variable de estado. Es el ejemplo para ver
  cómo se anidan los campos.
- `examples/button.pic` — un botón en RB1 enciende el LED de RB0:

```text
// Botón en RB1 enciende el LED de RB0
$pinMode[RB0;output]
$pinMode[RB1;input]
$while[true;
  $if[$getPin[RB1]==1;
    $setPin[RB0;1]
  ;
    $setPin[RB0;0]
  ]
  $delay[20]
]
```

  El `$delay[20]` es un antirrebote simple. Ojo con el hardware: un
  pin de entrada necesita una resistencia **pull-up o pull-down** para
  no quedar flotando y leer valores al azar. Este ejemplo asume
  pull-down (el botón conecta RB1 a 5 V y la resistencia lo mantiene
  en 0), así que lee 1 al presionar. Con pull-up es al revés: lee 1
  en reposo y 0 al presionar, y la condición sería
  `$getPin[RB1]==0`.
- `examples/for.pic` — parpadea RD0 cinco veces con un `$for` y se
  queda encendido (33 palabras):

```text
// Parpadea RD0 cinco veces y se queda encendido
$pinMode[RD0;output]
$for[i;0;5;
  $setPin[RD0;1]
  $delay[200]
  $setPin[RD0;0]
  $delay[200]
]
$setPin[RD0;1]
```

- `examples/funciones.pic` — funciones con parámetros y retorno
  (55 palabras): `parpadeo` recibe cuántas veces parpadear RB0 y
  `doble` devuelve el doble de su argumento, así que
  `$call[parpadeo;$call[doble;2]]` parpadea cuatro veces:

```text
// Funciones con parámetros y valor de retorno
$fn[parpadeo;veces;
  $for[i;0;$get[veces];
    $setPin[RB0;1]
    $delay[200]
    $setPin[RB0;0]
    $delay[200]
  ]
]
$fn[doble;n;
  $return[$sum[$get[n];$get[n]]]
]
$pinMode[RB0;output]
$call[parpadeo;3]
$delay[1000]
$call[parpadeo;$call[doble;2]]
```

## Detalles que vale la pena mirar en el código

- **`src/parser.rs`** — el parser descendente recursivo. Lo interesante:
  no hay una pasada que "parta campos"; cada `$funcion[...]` anidada
  consume sus propios `;` y `]` al parsearse, así que un `;` a nivel de
  instrucción siempre pertenece al `$if`/`$while` que lo envuelve.
- **`src/asm.rs`** — la tabla de codificación de instrucciones
  (MOVLW, BSF, DECFSZ, GOTO...) y un ensamblador de dos pasadas que
  resuelve etiquetas a direcciones.
- **`src/codegen.rs`** — cómo una expresión se evalúa en el registro W
  usando temporales, y cómo las comparaciones se reducen a una resta
  (`SUBWF`) más revisar las banderas Z y C de STATUS. Ahí está explicado
  por qué `a < b` es "hubo préstamo" (C = 0).
- **`$pinMode`** cambia de banco: los TRISx están en el banco 1
  (`0x86`/`0x87`/`0x88`), así que el código generado pone
  `STATUS.RP0`, toca TRISx y limpia RP0. La instrucción lleva el
  mismo `f` de 7 bits que PORTx; lo único que cambia es el banco.
- **`$for`** guarda el `fin` en una ranura dedicada por nivel de
  anidamiento (`__for_limit0` en `0x72`, etc.), fuera del alcance de
  los temporales de expresión, para que el cuerpo nunca lo pise. La
  prueba `i < fin` es la misma resta con banderas de las
  comparaciones: `SUBWF` y revisar C.
- **Funciones y niveles de llamada**: una llamada puede ocurrir
  con un valor estacionado en un temporal (`$sum[1;$call[doble;2]]`),
  una comparación a medias o un `$for` en curso, y la función
  llamada necesita su propio espacio de trabajo. Por eso los
  temporales, `__cmp` y los límites de `$for` se asignan por
  *nivel de llamada*: el código principal es el nivel 0 (las
  direcciones fijas de siempre) y cada función queda un nivel
  arriba de su llamador más profundo. Como la recursión está
  prohibida, ningún marco activo comparte nivel con su llamador y
  nada se pisa. Los bloques de nivel 1 en adelante (8 temporales,
  `__cmp` y 4 límites de `$for`) salen del espacio de variables.
- **Palabra de configuración** `0x3E32` en `0x2007`: oscilador HS,
  watchdog apagado, LVP apagado, protección de código apagada.
  El desglose bit por bit está en `src/lib.rs`.

## Límites actuales

- Solo `u8`, puertos B, C y D (sin A/E todavía) y sin
  interrupciones. Los `$for` se pueden anidar hasta 8 niveles en el
  código principal y 4 dentro de una función.
- **Sin recursión**: los parámetros viven en ranuras estáticas, así
  que una función no puede llamarse a sí misma, ni directa ni a
  través de otras; el compilador lo detecta y lo reporta con el
  ciclo (`recursion is not supported: f -> g -> f`). Ojo también
  con la pila de hardware: el 16F877A guarda solo 8 direcciones de
  retorno, y `$delay` ya usa un nivel, así que cadenas de llamadas
  muy profundas son responsabilidad tuya.
- Las variables siguen con alcance plano: un `$let` dentro de una
  función declara una global (y se reinicializa en cada llamada), y
  un contador de `$for` es la misma variable en todo el programa.
  Si un lazo principal llama a una función, no reutilices el nombre
  de su contador dentro de la función. Solo los parámetros son
  privados de cada función.
- `$delay` es **aproximado**: asume cristal de 4 MHz (ciclo de
  instrucción de 1 µs) y un lazo anidado con `DECFSZ` calibrado a ojo
  (~1.004 ms por cada ms pedido, sin contar el CALL). Con otro cristal
  el tiempo escala en proporción.
- Hay espacio para 64 bytes en el banco 0 entre variables,
  parámetros y bloques de trabajo por nivel de llamada.
- El programa debe caber en la página 0 (2048 palabras); no hay manejo
  de páginas todavía.
- Escribir un pin usa `BSF`/`BCF` sobre el puerto, que en el 16F877A
  es lectura-modificación-escritura: con cargas pesadas en varios
  pines puede dar sorpresas, es un clásico de este chip.

## Ejercicios siguientes sugeridos

1. **Multiplicación**: `$mul[a;b]` por sumas repetidas, ahora que
   ya hay funciones: puede ser una función de la librería estándar
   escrita en el propio lenguaje, o una subrutina del compilador.
   Sirve para sentir por qué los PIC chicos no traen instrucción de
   multiplicar.
2. **`$break`**: salir de un `$while`/`$for` antes de tiempo. El
   parser ya lleva la cuenta de lazos `$for` activos; habría que
   llevar también las etiquetas de salida en codegen.
3. **Ponerle nombre** al lenguaje y al IDE: ya tienen editor,
   funciones, puertos y ejemplos; solo les falta identidad.
