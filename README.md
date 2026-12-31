# micropyc

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

**micropyc** — *a MicroPython-style compiler for PIC microcontrollers.*
It compiles **Python / MicroPython-style** code straight to
**PIC16F877A** machine code (14-bit instruction words) and produces an
**Intel HEX** file for your programmer. No external tools: it does not use
gpasm or SDCC, the assembler/encoder is built into the project. It is
written in Rust with no dependencies (`std` only), to learn compilers
and Rust at the same time.

Be clear about what it is and is not: **it is not MicroPython running
on the PIC**. A 16F877A has 368 bytes of RAM; no interpreter fits
there. It is a **compiler** that accepts a subset of Python shaped
like MicroPython (`from machine import Pin`, `led.on()`,
`time.sleep(0.5)`) and translates it to `.hex` on your computer.
There is no REPL on the chip: you write, compile, flash. The
serial port does work, though: `print()` and `machine.UART` send
and receive over RC6/RC7 (see *UART and print* below).

> micropyc is not affiliated with the official MicroPython project; it
> only borrows the shape of its syntax.

> **Status: experimental.** The compiler is validated by its test
> suite (165 tests, including machine-code simulation of arithmetic,
> UART decimal conversion and control flow), but validation on real
> PIC16F877A hardware is still in progress: no program has been
> flashed and run on a physical chip yet. Treat generated `.hex`
> files as unproven on hardware until that first flash is done.

```python
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
button = Pin("RB1", Pin.IN)

while True:
    if button.value():
        led.on()
    else:
        led.off()
    time.sleep(0.5)
```

The pipeline is the classic one:

```
lexer -> parser -> AST -> codegen -> Intel HEX
```

> Historical note: the project was born as **pic-compiler**, with its
> own BDFD-style syntax (`$function[field;field]`); that syntax was
> retired, the project moved to MicroPython-style syntax only and was
> renamed **micropyc** on 2026-12-24, including the GitHub repository.

## Quick start

You need **Rust** (install it with [rustup](https://rustup.rs) if you
do not have it; any recent stable toolchain works, there are no
crates to download):

```sh
git clone https://github.com/Cyberghxst/micropyc
cd micropyc
cargo run -- examples/blink.py     # compile an example to .asm + .hex
cargo run --bin micropyc-ide       # local IDE at http://127.0.0.1:7878
cargo test                         # full test suite
```

The compiler binary is called `micropyc`
(`micropyc examples/blink.py` if you install it with
`cargo install --path .`).

Only `.py` files are compiled (a `.pic` or any other extension is a
clear error). Compiling produces two outputs **next to the source
file**:

- `blink.asm` — a readable listing: address, encoded word, labels and
  mnemonics, so you can see exactly what your code generated.
- `blink.hex` — Intel HEX with checksums and the configuration word
  at `0x2007`, ready for your programmer.

## The Python language

There is no `main()`: top-level statements run in order from reset,
and if the program ends, the PIC stays halted in a loop. Blocks are
by **indentation**, like real Python: 4 spaces (or tabs, but do not
mix), comments with `#`, and `:` at the end of
`if`/`while`/`for`/`def`. A suite on the same line is also allowed
(`if x: led.on()`), as is separating statements with `;`.

### Pins: `machine.Pin`

```python
from machine import Pin      # or: import machine  ->  machine.Pin(...)
led = Pin("RB0", Pin.OUT)
button = Pin("RB1", Pin.IN)
```

- The pin name is a string: `"RB0"`–`"RB7"`, `"RC0"`–`"RC7"`,
  `"RD0"`–`"RD7"`. PORTA and PORTE are not digital here: they are
  the ADC inputs (see the next section), and asking for them as a
  `Pin` is an error that points you to `ADC(...)`.
  Note: on the 16F877A several PORTC pins share functions with
  peripherals (USART on RC6/RC7, I2C on RC3/RC4, etc.); as plain
  digital I/O they work as long as you do not enable those
  peripherals.
- Creating the pin already configures its direction (TRISx): there
  is no separate step.
- Methods: `led.on()`, `led.off()`, `led.value()` to read (0 or 1,
  usable in conditions and expressions), `led.value(0|1)` to write —
  it also accepts an expression, `led.value(x)`, which turns on if
  `x` is not zero — and `led.toggle()` (an extra, not standard
  MicroPython). Writing a pin created with `Pin.IN` is a compile
  error. A pin can be aliased: `other = led`.
- No `pull=Pin.PULL_UP`: use an external pull-up/pull-down resistor,
  as in classic hardware. An input pin with no resistor floats and
  reads random values.

### Analog sensors: `machine.ADC`

```python
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))     # canonical MicroPython form
led = Pin("RB0", Pin.OUT)

while True:
    value = sensor.read()    # 0..255
    if value > 128:
        led.on()
    else:
        led.off()
    time.sleep_ms(100)
```

- `sensor.read()` performs a conversion and returns a `u8` from
  **0 to 255** (0 = 0 V, 255 = VDD): the top 8 bits of the 10-bit
  ADC, left-justified in `ADRESH`. It is used like any value: in
  assignments, expressions and conditions
  (`if sensor.read() > 128:`). And `sensor.read_u16()` returns the
  full **10-bit conversion, 0 to 1023**, as a `u16` (see the
  16-bit integers section): `value = sensor.read_u16()`,
  `if sensor.read_u16() > 512:`. Using it where a `u8` is expected
  is an error suggesting you assign it to a `u16` variable or
  convert with `u8(...)`. `ADC("RA0")` without the inner `Pin(...)`
  is also allowed, as is aliasing (`other = sensor`) and creating
  several ADCs on different channels: each `read()` selects its
  channel.
- The 8 channels of the 16F877A:

  | Channel | Pin | Channel | Pin |
  |---|---|---|---|
  | AN0 | RA0 | AN4 | RA5 |
  | AN1 | RA1 | AN5 | RE0 |
  | AN2 | RA2 | AN6 | RE1 |
  | AN3 | RA3 | AN7 | RE2 |

  Note: **RA4 has no ADC channel**. Asking for a non-analog pin
  (`ADC(Pin("RB0"))`) is an error with a line number listing the
  valid ones, and so is using the same name for a digital `Pin` and
  an `ADC`.
- The configuration is emitted **only once** at the start of the
  program, even with several ADCs: `ADCON1` with `ADFM=0` (left)
  and the `PCFG` that makes the channels you use analog with
  **Vref = VDD/VSS** reference, the `TRIS` of those pins as inputs,
  and `ADON=1`. Each read selects the channel in `ADCON0`, waits
  ~20 µs of acquisition, sets `GO/DONE` and waits for the hardware
  to clear it. The conversion clock is **Fosc/8** (at 4 MHz,
  TAD = 2 µs, within specification).
- **Hardware compromise (PCFG):** the 16F877A does not let you pick
  analog pins one by one; there are only a few fixed combinations.
  micropyc picks the one that makes your channels analog with the
  fewest extra pins, but sometimes pins you do not read stay analog:
  for example, reading only RA1 also leaves RA0 and RA3 analog, and
  reading any PORTE pin (RE0–RE2) together with others can leave
  **all eight** analog. Those extra pins are not usable as digital
  in that program (PORTA and PORTE are not digital in micropyc
  anyway) and their digital read would be 0. The generated `.asm`
  says what stayed analog:
  `PCFG=1110 (AN0 analog, Vref=VDD/VSS)`.
- Source impedance matters, as in classic hardware: a potentiometer
  of 10 kΩ or less is fine; a high-impedance source charges the
  sample-and-hold poorly in the ~20 µs of acquisition and the
  reading comes out low or unstable.

### PWM: `machine.PWM`

```python
from machine import PWM, Pin
import time

motor = PWM(Pin("RC2"), freq=1000, duty_u16=32768)
while True:
    for i in range(256):       # ramp 0..255
        motor.duty_u8(i)
        time.sleep_ms(10)
```

- There are only two PWM outputs on the 16F877A: **RC2 (CCP1)** and
  **RC1 (CCP2)**. Asking for another pin is an error that says so.
  `PWM("RC2", freq=1000)` is also allowed, as is the positional
  frequency `PWM(Pin("RC2"), 1000)`, aliasing (`other = motor`) and
  using both channels at once. The same pin cannot be a digital
  `Pin` and PWM, and there cannot be two PWM objects on the same
  channel.
- **`freq=` is required and literal** (an integer in Hz): the
  Timer2 period is fixed at compile time. At 4 MHz the possible
  range is **244 to 250000 Hz**. Watch out for the classic servo:
  **50 Hz does not come out of Timer2** (its floor is ~244 Hz); a
  servo needs another technique (software pulse or Timer1), not yet
  supported, and asking for `freq=50` is an error that explains it.
  micropyc picks the prescaler (1, 4 or 16) and `PR2` that come
  closest to the requested frequency with the highest duty
  resolution; the real frequency can differ a little from the
  requested one and the `.asm` says so: `PR2: period 250 counts,
  prescaler 4, 1000 Hz (requested 1000 Hz)`. For example,
  `freq=244` gives a real 244.1 Hz and `freq=3906` gives 3906.2 Hz.
- **Both channels share Timer2**, so RC1 and RC2 always run at the
  **same frequency**; only the duty is independent. Creating the
  second channel with a different `freq` is an error that explains
  it. The configuration is emitted **only once** at the start of
  the program: pins as inputs while configuring, `PR2`, duty 0, PWM
  mode in `CCPxCON`, Timer2 on, and only then the pins as outputs,
  so the output starts clean at 0%.
- **Duty**, in two MicroPython-style flavors:
  - `motor.duty_u16(x)`: a literal `x` from **0 to 65535** scales to
    the full **10 bits** of the hardware (0 = always off,
    65535 = always on, no glitches at the extremes). With a **`u16`
    variable** (`motor.duty_u16(level)`) it also works: it rounds
    to the nearest 1/256 step and scales with the same subroutine
    as `duty_u8`, so at runtime the resolution is 256 levels
    (0 and 65535 exact at the extremes).
  - `motor.duty_u8(x)`: `x` from **0 to 255**, meant for variables
    and for the ADC: a sensor value goes straight in,
    `motor.duty_u8(sensor.read())`. With a variable, a compiler
    subroutine scales it to `CCPRxL` (the PIC16 does not multiply
    or divide: it is multiplication by shifts and adds plus division
    by 255 by subtractions, up to ~2.5 ms in the worst case; keep
    that in mind in very tight loops). 0 is off and 255 is fully
    on, exact. `duty_u16(u8_variable)` scales the same way: the
    variable is a fraction from 0 to 255 of the total. `duty_u8`
    with a `u16` value is an error pointing to `duty_u16(...)`. A
    `duty_u8` literal uses the same mapping as the variable, so a
    value means the same thing both ways.
  - Initial duty in the constructor: `duty_u16=` or `duty_u8=`
    (only one). With no initial duty, it starts at 0%.
- `motor.freq()` reads the real frequency: it fits in a `u8`
  variable only if it is 255 Hz or less; above that, assign it to a
  `u16` (`f = u16(motor.freq())`) or it is an error telling you how
  many Hz it is (you already know at compile time). Changing the
  frequency afterwards is not allowed: it is fixed from the
  constructor, because Timer2 is shared.
- `motor.deinit()` turns the CCP module off and leaves the pin as
  an input, so it stops driving whatever is connected. Calling
  `duty_u8`/`duty_u16` again restarts it.
- **Hardware**: the PIC pin cannot power a motor. For a DC motor use
  a transistor (with a diode across the motor for the inductive
  spike) or a driver; for an LED, its usual resistor, and the PWM
  shows up as brightness.

### UART and print: `machine.UART`

```python
from machine import UART, ADC, Pin

uart = UART(1, baudrate=9600)   # or UART(1, 9600); default is 9600
sensor = ADC(Pin("RA0"))

print("micropyc ready")         # goes out over the UART
while True:
    value = sensor.read_u16()
    print("value:", value)      # "value: 512" + newline
    if uart.any():
        code = uart.readchar()  # blocks for one byte, returns its code
        uart.writechar(code)    # echo it back
```

- The 16F877A has **one USART**: **RC6 is TX, RC7 is RX**, fixed.
  Using RC6 or RC7 as a digital `Pin` in the same program is a
  compile error (in either order). The format is fixed **8N1**;
  spelling it out (`bits=8, parity=None, stop=1`) is accepted, any
  other value is an error. `tx=`/`rx=` do not exist: the pins
  cannot move. The setup is emitted **once** at the start of the
  program (`SPBRG`, `TXSTA` with TXEN, TRISC6/TRISC7 as inputs,
  `RCSTA` with SPEN+CREN), only if the program uses UART or
  `print`.
- **Baud rate is literal** and fixed at construction (no `init()`
  to change it later). micropyc picks `SPBRG`/`BRGH` closest to
  the request at 4 MHz and the `.asm` says the real rate. What
  the 4 MHz crystal can actually do:
  - `9600` → **9615 baud** real (SPBRG 25, BRGH=1, +0.16%).
  - `19200` → **19231 baud** real (SPBRG 12, BRGH=1, +0.16%).
  - `38400`, `57600` and `115200` **cannot be reached** closely
    enough at 4 MHz (115200 would come out at 125000, 8.5% off,
    which corrupts data), so asking for them is a compile error
    that names the nearest real rate. Any literal rate within
    2.5% of a real one is accepted; there is one USART, so the
    whole program shares one baud rate, and a second `UART(...)`
    with a different rate is an error.
- **`print(...)`** sends over the UART you created. If you never
  create one, the first `print` configures the default itself at
  **9600 baud** — so `print("value:", value)` alone just works;
  to use 19200, create the `UART` before the first `print`.
  Arguments are separated by a space and a newline goes at the
  end, like Python; `sep=` and `end=` accept strings
  (`print(1, 2, sep="-", end="\r\n")`), and `print()` sends just
  the newline. It prints strings (literal or variable), `u8` and
  `u16` values in decimal with no leading zeros (0 prints as
  `"0"`), `True`/`False`, and fixed lists/tuples as `[1, 20, 255]`
  / `(7, 8)`. Decimal conversion is a compiler subroutine
  (`__uart_print_u16`, repeated subtraction of 10000/1000/100/10,
  since the PIC16 has no divide); the tests simulate it for
  0, 9, 10, 99, 100, 255, 1000 and 65535. **f-strings** work too:
  `print(f"value: {value}")` streams the literal parts and the
  number's exact digits (see *f-strings* in the strings section);
  with no UART created, that first `print` configures the 9600
  default just like a plain `print`.
- **Writing**: `uart.write("hello")` (literal, string variable or
  concatenation), `uart.write([72, 105])` or a named list/tuple of
  byte codes, and `uart.writechar(code)` for one byte code or a
  1-character string. Sending blocks until the transmit register
  is free (`__uart_putc` polls `TXIF`), which at 9600 baud is
  about 1 ms per character: printing a long line takes its time.
  There is no `bytes` type; a list of codes is the equivalent.
- **Reading**: `uart.any()` returns 1 if a byte is waiting, 0 if
  not, without blocking. `uart.readchar()` (also spelled
  `uart.read()` / `uart.read(1)`) blocks until a byte arrives and
  returns its code as a `u8`. There is **no `readline()`**: a
  line's length is not known at compile time, so accumulate
  `readchar()` codes in a fixed list until `'\n'` and compare the
  codes — `examples/uart.py` does exactly that for `"on"`/`"off"`
  commands. Reception errors are handled in the read routine: an
  overrun (OERR) is cleared by toggling CREN, and a framing error
  (FERR) discards the bad byte, then it keeps waiting. The
  hardware buffers only 2 received bytes, so a program that
  sleeps long between reads can lose input.
- A UART can also be a **class field** (`self.uart = uart`, or
  created inside `__init__`) and live in a **library module**;
  `print` works inside functions and modules too.
- **Wiring**: RC6 (TX) and RC7 (RX) are **5 V TTL levels**. To
  talk to a computer use a **USB-to-serial adapter** (CP2102,
  CH340, FT232...): adapter RX → RC6, adapter TX → RC7, GND →
  GND, and open a serial terminal at 9600 8N1. **Never connect
  RC6/RC7 straight to a real RS232 port** (±12 V levels, inverted:
  it will not work and can damage the pin); that needs a MAX232
  in between.

Example in `examples/uart.py` (greeting, ADC value printed every
second, `"on"`/`"off"` commands over serial lighting the LED on
RB0, 650 words), also in the IDE selector.

### Time: `time.sleep`

```python
import time                  # or: from time import sleep, sleep_ms
time.sleep(0.5)              # seconds, accepts fractions
time.sleep_ms(20)            # whole milliseconds
time.sleep_us(5000)          # microseconds, minimum 1000 (1 ms resolution)
```

With a variable it also works: `time.sleep_ms(x)` waits `x`
milliseconds and `time.sleep(x)` waits `x` seconds (inside it is a
loop with a hidden counter). If `x` is a `u16`, the loop counts in
16 bits: `time.sleep_ms(wait)` with `wait = 1500` waits a second
and a half. The delay is **approximate**: it assumes a 4 MHz crystal
and a `DECFSZ` loop calibrated by eye (~1.004 ms per requested ms).
With another crystal the time scales in proportion. A literal sleep
of more than 60 seconds is an error: use a loop.

### Variables and expressions

- Normal assignment: `x = 5`, `x += 1`, `x -= 1`, `x *= 3`. The
  first assignment declares the variable. By default it is a
  **`u8`** (0–255), one byte in bank-0 RAM from `0x20`, and it
  overflows silently like the hardware (255 + 1 = 0). A literal
  greater than 255 declares a **`u16`** variable (0–65535, two
  bytes); see the next section.
- Operators `+`, `-`, `*`, `//`, `%`, `**`, `&`, `|`, `^`, `~`,
  `<<` and `>>` between expressions, with parentheses and Python
  precedence (full table in *Operators* below). Literals in
  decimal, `0x` hex, `0b` binary, `0o` octal and with `_`
  (`1_000`).
- Expressions of pure literals fold exactly at compile time:
  `x = 10 // 3` is 3 and `x = 200 + 100 - 100` is 200. If the
  result passes 255, the variable is born `u16`: `x = 300` and
  `x = 200 + 100` declare a `u16` worth 300. Past 65535
  (`x = 65536`) it is an error.
- **Multiplication and division**: the PIC16 has no multiply or
  divide instruction, so `x * y`, `x // y` and `x % y` compile to
  shift subroutines (`__mul16`/`__div16`), emitted only when used;
  `x * 3` (small constant, 0–16) stays repeated additions. See
  *Operators* below for widths, division by zero and limits.
- Comparisons `==`, `!=`, `<`, `>`, `<=`, `>=` in conditions.
  `True`/`False`, `not`, and a bare condition: `if button.value():`
  and `if x:` mean "not zero". **`and`/`or`** in `if`/`elif`/`while`
  conditions, with Python precedence (`not` > `and` > `or`),
  parentheses for grouping and real **short-circuit**: in
  `x == 1 and button.value()` the pin is only read if `x` is 1, and
  in `x == 1 or mark()` the function is only called if `x` is not 1.
  As a **value** it is not allowed (`x = a and b` is an error: in
  Python that returns an operand, not a boolean; assign inside an
  `if`). Chained comparisons work: `0 < x < 5` is `0 < x and
  x < 5` with the same short-circuit (a call in the middle is an
  error, since it would run twice; store it in a variable first).
  The ternary `a if cond else b` does not exist: assign inside an
  `if`/`else` instead.
- Floats only exist inside `time.sleep(...)`. No dicts: every
  variable is a `u8` or a `u16`, except fixed-size lists, tuples and
  strings (see below). `print()` sends over the UART (see *UART
  and print* above).

### 16-bit integers: `u16`

```python
counter = 1000           # literal > 255: born u16 (0..65535)
total = u16(0)           # force the width from the start
wait: u16 = 1500         # annotation, also allowed

counter += 1
if counter >= 1000:
    counter = 0

value = sensor.read_u16()   # full ADC: 0..1023
low = u8(counter)           # explicit conversion: low byte
```

- **Declaration.** A variable is `u16` if its first assignment is a
  literal (or literal expression) greater than 255, `u16(value)`,
  an annotation `x: u16 = 0` / `x: u16` (starts at 0), the result
  of `sensor.read_u16()`, another `u16` variable, a function that
  returns `u16`, or a module constant greater than 255. It takes
  **two contiguous bytes** of bank 0 (low first); if they do not fit
  next to the other variables, the error says so. The range is
  **0 to 65535**: an out-of-range literal (`x = 65536`, `u16(-1)`)
  is a clear error. There is no sign: subtraction wraps, `0 - 1` is
  65535 and `65535 + 1` is 0, just as `u8` wraps at 255.
- **Operations.** `+`, `-`, `*`, `//`, `%`, `**`, `&`, `|`, `^`,
  `~`, `<<`, `>>` and the augmented forms work in 16 bits, mixing
  `u8` and literals with **promotion**: `counter + x` with `x` a
  `u8` computes in `u16`, and `counter * x` too. A small-constant
  multiply (`counter * 3`, 0–16) stays repeated additions with
  carry; the rest goes through the shift subroutines (see
  *Operators*). Comparisons
  `== != < > <= >=` compare the high byte first and then the low,
  also with promotion (`counter > 255`, `255 < counter`), and the
  bare condition works (`if counter:`, `if not counter:`). In
  `and`/`or` it combines like a `u8`, with short-circuit.
- **Conversion.** A `u8` value assigns to a `u16` variable by
  promoting on its own (`total = x`). The other way **never
  silently**: assigning a `u16` to an already declared `u8`
  variable, passing it to a `u8` parameter, storing it in a list or
  using it where a `u8` goes is an error suggesting the way out:
  convert with `u8(counter)` (the low byte stays, 1000 → 232) or
  declare the variable `u16` from the start. `u8(300)` also wraps
  at compile time: it is 44.
- **Big `for`.** `for i in range(1000):` makes the loop variable a
  `u16` and counts to 999; `range(900, 1000)` too, and the limit
  can be a `u16` variable. An already declared `u8` variable cannot
  be the counter of a `u16` range (clear error; use a new name).
  `range(256)` is still the usual `u8` loop that exits on wrap, and
  `range(65536)` is an error: the exclusive end does not fit, count
  with a `while`. Nested `u16` loops store their limit in two
  slots, so in the main code 4 nested `u16` levels fit (2 inside a
  function), mixable with `u8` loops.
- **Functions.** A `u16` parameter is annotated:
  `def double(n: u16) -> u16:`. The return can be annotated
  (`-> u16`) or is **inferred**: if a `return` gives back something
  obviously `u16` (a big literal, `u16(...)`,
  `sensor.read_u16()`, a `u16` global/parameter/local or a call to
  another `u16` function), the function returns `u16` unannotated.
  A `u8` argument promotes to the `u16` parameter; a `u16` argument
  to a `u8` parameter is an error. The `u16` return travels with
  the low byte in W and the high byte in a dedicated slot
  (`__ret_hi`).
- **Classes and libraries.** A field can be `u16`:
  `self.total = 5000`, `self.total = u16(0)`,
  `self.total = start` with `start: u16`, or passing a `u16` value
  to the constructor. Each instance reserves its two bytes and the
  methods read, increment and return it like any `u16`. In a
  library, an ALL-CAPS constant greater than 255 (`LIMIT = 1000`)
  is substituted as a literal and declares `u16` where assigned; a
  lowercase module variable (`limits.counter = u16(0)`) reserves
  its two bytes.
- **Hardware.** `sensor.read_u16()` returns the **10 bits** of the
  ADC (0–1023): it rebuilds the value from `ADRESH`/`ADRESL`
  without changing the `.read()` configuration, so mixing both
  reads in one program is safe. `motor.duty_u16(level)` with a
  `u16` variable scales the full range with 256-level resolution at
  runtime (the literal does use the 10 bits).
  `time.sleep_ms(wait)` with `wait` a `u16` waits up to 65535 ms.
- **Limits.** Lists and tuples still hold `u8` elements: **there are
  no `u16` lists** (storing a `u16` in a list is an error; use two
  lists, low and high byte, or a `u16` variable). A list index is
  `u8` (`data[u8(i)]` if `i` is a `u16`). Unpacking (`a, b = ...`)
  moves `u8` values; assign the `u16` on its own line. No `u32`, no
  sign and no floats: 16 bits is the ceiling for now.

Example in `examples/u16.py` (potentiometer on RA0 with
`read_u16()` and a 512 threshold, a sample counter to 1000,
163 words), also in the IDE selector.

### Operators

```python
percent = (value >> 2) * 100 // 255   # ADC 0..1023 -> 0..100
rest = value % 100
mask = (1 << bits) - 1                # bits low bits set
led.value((mask >> 2) & 1)            # take one bit out
inverted = ~mask & 0x0F               # flip inside the width
square = x ** 2
```

- **Widths and wrapping.** Every operator works in `u8` and in
  `u16`, and the result wraps in its width like the hardware:
  `255 * 255` in a `u8` is 1, `65535 * 2` in a `u16` is 65534.
  When the context asks for `u16` (assigning to a `u16` variable,
  returning `u16`, or one operand already `u16`), the operation
  **promotes** and the full result survives: `total = x * y` with
  `x`/`y` at 255 gives 65025. Watch the wrap when scaling: an ADC
  reading times 100 passes 65535, so the example shifts down to
  0..255 first. `~` flips inside the width: `~x` is `255 - x` in
  `u8` and `65535 - a` in `u16`. Negative constants work as masks
  truncated to the width: `x & -1` is `x`, `x & ~0x0F` keeps the
  high nibble.
- **Multiply/divide subroutines.** The PIC16 has no multiply or
  divide instruction: variable `*` compiles to `__mul16`
  (shift-and-add over 16 passes) and `//`/`%` to `__div16`
  (restoring division, 17-bit remainder so divisors past 32767
  work). Each is emitted **only if the program uses it**, and
  together they reserve an **8-byte scratch block** in bank 0
  (`__arith_*`) after the variables; if it does not fit, the error
  says so. Multiplication by a small constant (0–16) on a plain
  variable stays repeated additions with no subroutine, as before.
  Both subroutines cost one hardware stack level, like the delay.
  Timing at 4 MHz: a multiply or divide takes roughly
  16 passes of ~15 instructions, about 250 µs worst case.
- **Division by zero.** A literal zero divisor (`x // 0`, `x % 0`)
  is a compile error. A zero that only shows up at runtime never
  hangs the PIC: the quotient **saturates** to the width maximum
  (255 in `u8`, 65535 in `u16`) and the remainder is the dividend
  (`x % 0` is `x`). If that is not what your program wants, check
  the divisor first. `/` is float division in Python and stays
  rejected, with an error pointing at `//`.
- **Shifts.** `<<` and `>>` are logical (zeros enter). A literal
  count unrolls into that many `RLF`/`RRF`; a variable count loops
  and is **capped at the width**: shifting a `u8` by 8 or more, or
  a `u16` by 16 or more, gives 0, exactly like Python on bounded
  ints. The count can be `u8` or `u16` and never widens the
  result; a negative literal count is an error. Augmented forms
  all work: `&= |= ^= <<= >>= *= //= %= **=`, on variables, class
  fields, module variables and list elements (`data[i] &= 0x0F`).
- **Power.** `x ** n` only with a **literal exponent 0–8**: it
  desugars to repeated multiplication (`x ** 0` is 1, `x ** 2` is
  `x * x`), inheriting the width and wrap of `*`. A variable,
  negative or larger exponent is a clear error (use a loop with
  `*=`); a call as the base is too, since it would run once per
  factor. Pure literals fold right-associatively like Python:
  `2 ** 3 ** 2` is 512.
- **Precedence** is Python's, tightest first:

  | Operators | Notes |
  |---|---|
  | `**` | right-associative; tighter than a unary on its left (`-2 ** 2` is `-(2 ** 2)`) |
  | `~`, unary `-`/`+` | `~x + 2` is `(~x) + 2` |
  | `*`, `//`, `%` | `/` rejected (float division) |
  | `+`, `-` | |
  | `<<`, `>>` | `x + 1 << 3` is `(x + 1) << 3` |
  | `&` | |
  | `^` | |
  | `\|` | `x & 1 == 1` compares `(x & 1)` |
  | comparisons | chainable: `0 < x < 10` |
  | `not` | |
  | `and` | short-circuit, conditions only |
  | `or` | short-circuit, conditions only |

Example in `examples/operators.py` (potentiometer on RA0 to a
percentage with `*`/`//`, remainder with `%`, an LED bar built
with `<<` and read out bit by bit with `>>`/`&`, printed over
UART, 614 words), also in the IDE selector.

### Control flow and functions

```python
if x == 1:
    led.on()
elif x == 2:
    led.off()
else:
    led.toggle()

while x < 10:
    x += 1

for i in range(5):        # 0, 1, 2, 3, 4 (exclusive end)
    led.toggle()
for i in range(1, 5):     # 1, 2, 3, 4
    total += i
```

- `for` accepts `range(n)`, `range(a, b)`, a list/tuple
  (`for v in data:`) or a string (`for c in message:`, codes),
  counting by 1 (a `range` with a step other than 1 is an error).
  `range(256)` (or `range(a, 256)`) is the `u8` loop that walks
  0..255 and exits when the counter wraps to 0, just right for duty
  or brightness ramps; a larger end (`range(1000)`) makes the
  counter a `u16` (see the 16-bit section). The limit is evaluated
  **only once** before the loop. `for` loops can nest with different
  variables (up to 8 `u8` levels in the main code, 4 inside a
  function; each `u16` level takes two of those slots); reusing the
  enclosing loop's variable is an error.
- **`break`** exits the innermost loop and **`continue`** jumps to
  the next round: in `while` it re-evaluates the condition and in
  `for` it first increments the counter and then re-evaluates
  (otherwise the loop would never advance). Outside a loop they are
  an error with a line number, and inside a `def` they only affect
  that function's loops, never the caller's loop, just like Python.
- `def name(param1, param2):` with `return expr` or a bare `return`
  (returns 0, same as reaching the end of the body). Definitions go
  only at the top level, but can be before or after the code that
  calls them. **Default values and keyword arguments** work like
  Python: `def blink(times=3, wait=200):` can be called as
  `blink()`, `blink(5)`, `blink(wait=500)` or `blink(5, wait=500)`,
  and the same holds for methods and class constructors
  (`Sensor(scale=100)`). Defaults are compile-time constants: a
  `u8`/`u16` literal (a default above 255 makes the parameter
  `u16`) or a fixed string (mainly useful stored into a class
  field, `def __init__(self, name="led"):`). Parameters with
  defaults go last, as in Python. Clear errors, all with line
  numbers: a missing required argument, an unknown keyword, the
  same argument given twice (`blink(1, times=2)`), a positional
  argument after a keyword, and `*args`/`**kwargs` in a definition
  or a call (there is no runtime argument tuple on the PIC).
  Parameters are private
  slots of each function, `u8` by default or `u16` with an
  annotation (`def double(n: u16) -> u16:`; the `u16` return is
  also inferred, see the 16-bit section). A parameter can share a
  name with a global: inside, the parameter wins. The `u8` return
  value travels in the W register (the `u16` also carries the high
  byte in `__ret_hi`) and can be used in expressions:
  `blink(double(2))`.
- **No recursion**, direct or mutual: parameters live in static
  slots, so a function cannot be active twice; the compiler reports
  the cycle (`f -> g -> f`).
- Flat scope: variables are global. An assignment inside a function
  to a new name creates a global that is reinitialized on each call;
  assigning to an existing global modifies it. Only parameters are
  private. If a main loop calls a function, do not reuse its counter
  name inside the function.
- Built-in imports: `machine` (with `Pin`, `ADC` and `PWM`) and
  `time` (with `sleep`, `sleep_ms`, `sleep_us`), at the top level
  and with aliases if you want (`import time as t`,
  `from machine import Pin as P`). Your own modules and libraries
  are in the next section.

Compile errors carry the file and line number and say what to do:
indentation that does not line up, an invalid pin, an unknown
method, an undefined variable, writing an input pin, a literal that
does not fit in `u16`, a `u16` where a `u8` goes, an import that does
not exist, etc.

### Imports, libraries and packages

Your program can live in several `.py` files and you can create your
own libraries. Everything compiles together into **a single `.hex`**:

```python
# utilities.py  (next to main.py)
from machine import Pin
import time

WAIT = 150
led = Pin("RD0", Pin.OUT)
count = 0

def pulse():
    count += 1
    led.on()
    time.sleep_ms(WAIT)
    led.off()
    return count
```

```python
# main.py
import utilities
from utilities import WAIT, pulse as heartbeat
import leds            # standard library, lib/leds.py

leds.blink(3)
while True:
    heartbeat()
    if utilities.count >= 10:
        utilities.count = 0
```

Supported forms: `import module`, `import package.module`,
`import module as alias`, `from module import function, CONSTANT`,
`from package.module import function as alias` and
`from module import *` (a clear error if a name clashes with
something you already defined). Imports go at the top level.

How each module is found, in order:

1. The main file's folder: `utilities.py` next to `main.py`, or
   `package/module.py` for `import package.module`. A package's
   `__init__.py` is **optional**: a folder without one works as a
   package (namespace), and if it has one, its code runs as the
   module's and its names are imported with
   `from package import name`.
2. `lib/` folders: next to the main file, in the current folder and
   next to the micropyc executable. That is where the project's
   standard library lives.
3. The standard library **embedded** in the compiler (`lib/leds.py`:
   two LEDs on RB0/RB1 with `blink`, `alternate` and `all_off`),
   which is the one the IDE sees.

Semantics, designed for the PIC:

- The top-level code of each imported module runs **once at the
  start**, in dependency order, before `main` (configuring pins in
  the library works).
- Only **reachable** code is included: a library function nobody
  calls takes up no flash.
- ALL-CAPS module constants (`WAIT = 150`, `GREETING = "hello"`) are
  substituted at compile time and take up no RAM. Lowercase module
  variables are globals owned by the module: they are read and
  written qualified (`utilities.count = 0`) or imported by name.
- Each module has its own namespace: two libraries can each have
  their `led` and their `count` without stepping on each other.
  Assigning to an imported name is an error (assign to
  `module.variable`).
- Import cycles (`a` imports `b`, `b` imports `a`) are an error with
  the full chain. A missing module or name too, with file and line
  and the list of names that do exist.
- No relative imports (`from . import x`): import by name.
- In the IDE, `import leds` works (embedded library); importing a
  file of yours from the editor gives a clear error, because the IDE
  compiles text with no folder: for multi-file programs use the CLI
  `micropyc main.py`.

Full example in `examples/libraries/` (`main.py` + a local
`utilities.py` + `lib/leds.py`, 100 words).

### Classes

Classes with **static** instances: each object is created once at
the top level, reserves its fields in RAM and its methods compile as
that instance's own functions. There are no dynamic objects on the
PIC; the class is a compile-time template.

```python
from machine import Pin
import time

class Led:
    def __init__(self, pin):
        self.pin = pin        # a real Pin field
        self.state = 0        # a u8 field
        self.count = 0

    def toggle(self):
        if self.state:
            self.pin.off()
            self.state = 0
        else:
            self.pin.on()
            self.state = 1
        self.count += 1

red = Led(Pin("RB0", Pin.OUT))
green = Led(Pin("RB1", Pin.OUT))

while True:
    red.toggle()
    if red.count >= 10:
        green.toggle()
        red.count = 0
    time.sleep_ms(250)
```

- `__init__(self, ...)` is optional; fields are born from
  `self.field = ...` assignments in any method and start at 0 if
  `__init__` does not touch them.
- A field can hold a **Pin, ADC, PWM or UART**: pass it when creating the
  instance (`Led(Pin("RB0", Pin.OUT))`, stored with
  `self.pin = pin`) or create it inside `__init__`
  (`self.pin = Pin("RB0", Pin.OUT)`), and use it with
  `self.pin.on()`, `self.sensor.read()`, `self.motor.duty_u8(x)`.
- Methods with parameters and `return`, calls between methods with
  `self.other()`, reading/writing fields from outside (`red.count`,
  `red.count = 0`, `red.count += 1`) and instance aliases
  (`same = red` is the same object).
- Classes can also live in a library and be imported:
  `from things import Led`.
- **`@property`**: a getter read like a field, with an optional
  setter written like one:
  ```python
  class Gauge:
      def __init__(self):
          self._level = 0

      @property
      def level(self):
          return self._level

      @level.setter
      def level(self, value):
          self._level = value

  gauge = Gauge()
  gauge.level = 40     # calls the setter
  gauge.level += 2     # getter, add, setter
  x = gauge.level      # calls the getter, no parentheses
  ```
  Keep the real value in a backing field (`self._level`); reading
  `self.level` inside its own getter is a clear recursion error.
  A property with only a getter is read-only (assigning it is a
  clear error), one with only a setter cannot be read, and
  `obj.level()` is an error pointing at `obj.level`. Properties
  are inherited and can be overridden per accessor: overriding
  only the getter keeps the base setter, a subclass can add a
  setter to an inherited getter, and `super().level` reads the
  base getter. A setter whose getter returns `u16` (or that stores
  into a `u16` field) takes a `u16` value, so `+=` feeds the
  getter result back in. Every other decorator is a clear error,
  including `@staticmethod`/`@classmethod` (not implemented: use a
  plain function or a normal method), and `@property` outside a
  class too.
- **Single inheritance**: `class Led(Device):` inherits the base
  fields and methods, can add fields in its own `__init__` and
  override methods (the override wins). Call the base constructor
  with `super().__init__(...)` to initialize the inherited fields
  (a hardware or string argument reaches the base field even
  under another parameter name), and any base method with
  `super().method(...)`. Dispatch is static per instance: a base
  method calling `self.alarm()` reaches the subclass override for
  that instance, while `super().alarm()` reaches the base version.
  A subclass without `__init__` inherits the base constructor.
  The base can live in the same file or in a library
  (`from things import Device`, `class Led(things.Device):`).
  `isinstance(obj, Class)` folds to 1 or 0 at compile time (true
  for the class and every ancestor; a tuple of classes works too).
- Limits, all with clear errors: no multiple inheritance, no
  inheritance cycles, no inheriting from the built-ins
  (`class Led(Pin)`; hold the Pin in a field instead), no nested
  classes, no class attributes (fields go in `__init__`), no
  objects as parameters or return values, and instances are
  created only at the top level. Each `u8` field of each instance
  takes one of the 64 bank-0 bytes (a `u16` field, two): if they
  do not fit, the error says so.

Examples in `examples/classes.py` (`Led` and `Counter` classes, two
independent Led instances, 132 words), `examples/sugar.py`
(`@property` percent from an ADC, defaults/kwargs and an f-string,
439 words) and
`examples/inheritance.py` (`Device` → `Led`/`Buzzer` sharing
pin/state, overriding `alarm()`/`toggle()`, `super()` and
`isinstance`, 150 words), also in the IDE selector.

### Fixed-size lists and tuples

**Fixed-size** lists and tuples, decided at compile time: each
element is a `u8` and takes one bank-0 byte, contiguous. They do not
grow or shrink (there is no `append`/`pop`), but a list does change
its elements by index; a tuple is immutable.

```python
from machine import ADC, Pin

sensor = ADC(Pin("RA0"))
data = [1, 2, 3]           # a 3-element list
point = (10, 20)           # an immutable tuple
one = (5,)                 # a one-element tuple

i = 1
x = data[i] + data[-1]     # variable index and from the end
data[i] = sensor.read()    # elements are u8 expressions
data[0] += 1
n = len(data)              # compile-time constant: 3

total = 0
for v in data:             # walk the elements
    total += v
for j in range(len(data)):
    total += data[j]
for v in (4, 5, 6):        # literals too
    total += v

a, b = point               # unpacking
a, b = b, a                # swap, like Python
```

- A literal index is validated at compile time (`data[3]` with 3
  elements is an error, as is `data[-4]`); `data[-1]` is the last
  one. A **variable index is not checked at runtime**: it is added
  to the base address and accessed with FSR/INDF, so an out-of-range
  index reads or writes another bank-0 address (or bank 1 if it goes
  far enough). Walk with `range(len(data))` or `for v in data:` so
  you do not step out.
- Reassigning the whole list is allowed only at the **same size**
  (`data = [9, 8, 7]`, and it can change list ↔ tuple).
  `other = data` creates an **alias**: it is the same RAM, mutating
  one shows in the other. If `other` was already a list of the same
  size, `other = data` **copies** element by element.
- In functions: a top-level list can be read and mutated from any
  `def`, and a list declared inside a `def` is static (it is
  reinitialized every time the assignment runs; the same name in two
  functions is the same list, like the other variables). They
  **cannot** be passed as a parameter or returned with `return`: a
  clear error suggesting you leave it at the top level.
- As a class field too: `self.values = [0, 0, 0]` in `__init__`,
  then `self.values[i]`, `obj.values[1] = 8`, `len(obj.values)`,
  `for v in obj.values:`. Each instance reserves its own bytes.
- In libraries the same: `utilities.values[1]`,
  `utilities.values[0] = 9`, `len(utilities.values)`.
- Limits, all with clear errors: no empty list/tuple (write
  `[0, 0, 0]`), no nesting (`[[1], 2]` no), no slices
  (`data[1:3]` no), no size-changing methods
  (`append`/`pop`/`insert`/`remove`/`extend`/`clear`/`sort`/
  `reverse` explain the fixed size; `index`/`count` neither, they
  are done with a `for`). If the elements do not fit in the 64
  bank-0 bytes next to the other variables, the error says so.

Example in `examples/lists.py` (a 4-LED sequence from a list of
patterns, 93 words), also in the IDE selector.

### Fixed-size strings

A string is a fixed sequence of **`u8` codes**: one bank-0 byte per
character, contiguous, with no terminator byte (the length is known
at compile time at each use). It is immutable like a tuple:
reassigning the whole string at the same size is allowed, changing
a character is not. Characters are one-byte ASCII/Latin-1 codes
(the n-tilde is 241), not UTF-8.

```python
command = "on "           # same size as "off"
message = "he" + "llo"    # concatenation: "hello"
greeting = message + "!"  # a new string, another size: "hello!"
echo = "ab" * 3           # repetition with a literal count
letter = chr(65)          # a 1-character string: "A"

n = len(message)          # compile-time constant: 5
x = message[0]            # code of 'h' (104)
y = message[-1]           # code of 'o'
i = 1
z = message[i]            # variable index, with FSR/INDF

if command == "on ":      # character-by-character comparison
    led.on()
elif command != "off":
    led.off()

for c in greeting:        # walk the codes
    total += c

a, b = "xy"               # unpacking codes
shout = "hello".upper()   # upper/lower only on literals
```

- Literals with single or double quotes, adjacent ones that
  concatenate (`"he" "llo"`), and escapes `\n`, `\t`, `\r`, `\0`,
  `\\`, `\'`, `\"`, `\xNN`. A character that does not fit in one
  byte is a clear error suggesting `\xNN`. No triple-quoted strings
  or docstrings.
- `len(message)`, `len("hello")` and `len("he" + "llo")` are
  compile-time constants. A literal index is validated at compile
  time and a **variable one is not checked at runtime**, just like
  lists: walk with `range(len(message))` or `for c in message:` so
  you do not step out. The empty string `""` exists only at compile
  time: `len` 0, it takes no RAM, it is never equal to a non-empty
  one and its `for` does not loop.
- Comparison only `==` and `!=`, against a literal, another string,
  a concatenation or `chr(x)`, with short-circuit on the first
  differing character; different lengths are decided at compile
  time. No lexicographic order (`<`/`>` are errors: compare
  `len(...)` or codes, `message[0] < ord("m")`). `if message:` is
  true if it is not empty.
- Concatenation `+` between strings (literal or variable) creates a
  new string of compile-time-known length; `*` repeats with a
  literal count. Since each name's size is fixed,
  `message += "llo"` and reassigning a different length are errors:
  build the long string under another name
  (`greeting = message + "!"`).
- `ord("A")` gives the code (also `ord(letter)` if it measures 1)
  and `chr(x)` is the 1-character string with code `x`; assigned to
  a `u8` variable that already exists, `chr(x)` is simply the code
  `x`.
- `.upper()`/`.lower()` only fold over literals at compile time
  (`"hello".upper()`, `command == "ON".lower()`). The other methods
  (`split`, `strip`, `join`, `format`, `find`...) are clear errors:
  there is no runtime string library.
- **f-strings**: `f"value: {x}"` interpolates `u8`/`u16`
  expressions, fixed strings and `True`/`False`; `{{` and `}}`
  write literal braces, `f"{x=}"` is the debug form (`x=5`), and an
  f-string concatenates with adjacent literals
  (`"value: " f"{x}"`). Two places, two shapes:
  - In **`print(...)` / `uart.write(...)`** it *streams*: literal
    parts go out character by character and a plain decimal
    interpolation reuses `__uart_print_u16`, so the digits are
    exact, like Python (`x = 5` prints `value: 5`, no padding).
    A call inside (`f"{sensor.read()}"`) is evaluated once.
  - **Assigned to a fixed string** (`message = f"value: {x}"`) the
    length must be known at compile time, so each interpolation
    reserves its type's maximum digits (`u8` decimal 3, `u16`
    decimal 5, hex 2/4, binary 8/16, or the format width if
    larger) and shorter numbers are padded on the left: with
    `x = 5`, `message` holds `"value:   5"` (10 characters); with
    `x = 255`, `"value: 255"`. It then compares, indexes and
    prints like any fixed string (`message == f"value: {x}"`
    works). If you want the exact digits in a variable, there is
    no variable-length string on the PIC: print the f-string
    directly instead.
  - Format specs: `{x}`, `{x:3d}` (pad with spaces to at least 3),
    `{x:03d}` (pad with zeros: `005`), `{x:x}` / `{x:04X}` (hex,
    lower/upper) and `{x:08b}` (binary); width 0–32 is a minimum
    when streaming and the reserved length when assigned (if
    larger than the type maximum). Everything else — `{x:.2f}`,
    alignment (`{x:<5}`), sign (`{x:+d}`), grouping (`{x:,}`),
    precision, conversions (`{x!r}`), a spec on a string, and
    interpolating a list/tuple/`None`/float/comparison — is a
    clear error naming the supported forms.
- In functions: a top-level string is read and compared from any
  `def`, and one declared inside a `def` is static, like lists. It
  is not passed as a parameter or returned with `return` (pass a
  code: `message[0]`).
- As a class field: `self.name = "hello"` in `__init__`, or storing
  a literal that arrives as an argument (`red = Card("red")` with
  `self.name = name`); then `obj.name == "red"`, `len(obj.name)`,
  `for c in obj.name:`. Each instance reserves its bytes.
- In libraries: an ALL-CAPS constant (`GREETING = "hello"`) is
  substituted as a literal at each use and takes no RAM; a lowercase
  module variable (`texts.command`) does reserve its bytes and
  compares the same way.
- If the characters do not fit in the 64 bank-0 bytes next to the
  other variables, the error says so.

Example in `examples/strings.py` (a simulated `"on "`/`"off"`
command that lights an LED and walking `"hello!"` character by
character, 215 words), also in the IDE selector.

### What each construct generates

| You write | It generates |
|---|---|
| `led = Pin("RB0", Pin.OUT)` | `BSF STATUS,RP0` + `BCF TRISB,0` + `BCF STATUS,RP0` |
| `button = Pin("RB1", Pin.IN)` | same with `BSF TRISB,1` |
| `led.on()` / `led.off()` | `BSF PORTB,0` / `BCF PORTB,0` |
| `button.value()` | `MOVLW 0` / `BTFSC PORTB,1` / `MOVLW 1` |
| `sensor = ADC(Pin("RA0"))` | one-time setup at the start: `ADCON1` (PCFG) + `TRISA,0` input + `ADON=1` |
| `sensor.read()` | `ADCON0` with channel + ~20 µs wait + `GO/DONE` + polling + `MOVF ADRESH,W` |
| `sensor.read_u16()` | same + rebuild 10 bits: `(ADRESH << 2) \| (ADRESL >> 6)`, high byte `ADRESH >> 6` |
| `motor = PWM(Pin("RC2"), freq=1000)` | one-time setup: `PR2` + Timer2 prescaler, `CCP1CON` PWM mode, `TRISC,2` output |
| `motor.duty_u16(32768)` | literal scaled to 10 bits: `CCPR1L` + low bits in `CCP1CON<5:4>` |
| `motor.duty_u8(i)` | `CALL __pwm_scale_u8` (scales 0..255 to `CCPR1L`) + `MOVWF CCPR1L` |
| `motor.duty_u16(level)` | round the `u16` to the nearest 1/256 step + `CALL __pwm_scale_u8` |
| `motor.deinit()` | `CLRF CCP1CON` + `TRISC,2` as input |
| `led.value(x)` | comparison + `BSF`/`BCF` |
| `time.sleep(0.5)` | `MOVLW 250` + `CALL __delay_ms`, twice |
| `time.sleep_ms(x)` | hidden `for` loop with a 1 ms delay per round |
| `x = 5` / `x += 1` | `MOVLW`/`ADDWF` + `MOVWF x` |
| `counter = 1000` | temporary pair + `MOVWF counter` / `MOVWF counter+1` (2 bytes) |
| `counter += 1` | low-byte addition + `BTFSC STATUS,C` carry to the high byte |
| `if counter > 512:` | high-byte comparison, then low, with Z/C flags |
| `if x < 10:` | `SUBWF` subtraction + check Z/C flags |
| `if a and b:` / `if a or b:` | jumps that skip the right side (short-circuit) |
| `for i in range(5):` | counter + stored limit, test `i < end` |
| `for i in range(1000):` | `u16` counter + limit in two slots, 16-bit test |
| `break` / `continue` | `GOTO` to the loop end / to the next round (in `for`, to the `INCF`) |
| `def f(n): return n * 2` | subroutine after main, return in W |
| `def f(n: u16) -> u16:` | parameter in two slots, low return in W and high in `__ret_hi` |
| `import utilities` + `utilities.pulse()` | module init before main + `CALL` to its qualified function; the unused is not emitted |
| `red = Led(Pin("RB0", Pin.OUT))` | `red__state`/`red__count` fields in RAM + `PinMode` + `CALL` to its `__init__` |
| `red.toggle()` | `CALL` to that instance's method function |
| `data = [1, 2, 3]` | 3 contiguous bank-0 bytes, initialized in order |
| `data[i]` (variable i) | `MOVF i,W` + `ADDLW base` + `MOVWF FSR` + `BCF STATUS,IRP` + `MOVF INDF,W` |
| `data[i] = x` | parked address, evaluated value, `MOVWF INDF` |
| `for v in data:` | hidden counter 0..len-1 + `v = data[counter]` per round |
| `message = "hello"` | 5 contiguous bank-0 bytes with the codes, no terminator |
| `message[i]` (variable i) | same as `data[i]`: FSR/INDF over the string base |
| `command == "on "` | code comparison character by character, with short-circuit |
| `greeting = message + "!"` | copy of `message`'s codes + the literal, in new RAM |
| `for c in message:` | hidden counter 0..len-1 + `c = message[counter]` per round |
| `uart = UART(1, baudrate=9600)` | one-time setup: `SPBRG` 25 (9615 baud) + `TXSTA` TXEN/BRGH + TRISC6/7 inputs + `RCSTA` SPEN/CREN |
| `print("value:", value)` | one `CALL __uart_putc` per character + `CALL __uart_print_u16` for the number + newline |
| `uart.write("hi")` | `MOVLW 'h'` + `CALL __uart_putc`, per character |
| `uart.any()` | `MOVLW 0` / `BTFSC PIR1,RCIF` / `MOVLW 1` |
| `code = uart.readchar()` | poll `RCIF` (clearing OERR via CREN, discarding FERR bytes) + `MOVF RCREG,W` |
| `z = x * y` | operands into `__arith_a`/`__arith_b` + `CALL __mul16` (shift-and-add) + result from `__arith_r` |
| `z = x // y` / `z = x % y` | `CALL __div16` (restoring division); quotient in `__arith_a`, remainder in `__arith_r` |
| `y = x & 0x0F` / `x \| y` / `x ^ y` | `ANDWF` / `IORWF` / `XORWF` with the parked operand (byte by byte in `u16`) |
| `y = ~x` | `XORLW 255` (both bytes in `u16`) |
| `y = x << 3` | `BCF STATUS,C` + `RLF` three times (literal count unrolls) |
| `y = x << n` | count capped at the width + a `RLF` loop decrementing it |
| `y = x ** 2` | `x * x`: repeated addition if it fits the small-constant path, else `CALL __mul16` |
| `if 0 < x < 10:` | two comparisons joined by a short-circuit jump |
| `def blink(times=3)` + `blink(wait=500)` | defaults/keywords resolved at compile time: the missing arguments are filled with their constants, same `CALL` |
| `gauge.level` / `gauge.level = 40` | `CALL` to that instance's property getter/setter function |
| `print(f"value: {x}")` | literal characters via `__uart_putc` + `CALL __uart_print_u16` for the exact digits |
| `message = f"value: {x}"` | fixed bytes: literal codes + one digit character per reserved position (pad or digit), built with division by 100/10 |

### Python examples

- `examples/blink.py` — blink on RB0 (25 words).
- `examples/button.py` — button on RB1 lights the LED on RB0, with
  `time.sleep_ms(20)` as simple debounce (31 words). It assumes
  pull-down: it reads 1 when pressed. With pull-up it is the other
  way and the condition would be `if not button.value():`.
- `examples/counter.py` — count from 0 to 10 and turn RB1 on
  (31 words).
- `examples/sequence.py` — two LEDs alternating with `if`/`else`
  (39 words).
- `examples/for.py` — blink RD0 five times with `for` and leave it
  on (33 words).
- `examples/functions.py` — `def` with parameters and return,
  `for i in range(times)` and `return n * 2` (55 words).
- `examples/search.py` — wait for the button with a time limit:
  `break` when pressed, `continue` skips two rounds and conditions
  with `and`/`or` (92 words).
- `examples/sensor.py` — potentiometer or LDR on RA0 with
  `ADC(Pin("RA0"))`: a 4-LED bar on RB0–RB3 according to the value
  read (100 words).
- `examples/motor.py` — potentiometer on RA0 controls a DC motor
  (or an LED's brightness) with PWM on RC2 at 1000 Hz: the ADC value
  goes straight to `duty_u8` (103 words).
- `examples/classes.py` — `Led` (Pin field) and `Counter` classes,
  two independent instances (132 words).
- `examples/inheritance.py` — single inheritance: `Device` with
  pin/state, `Led` and `Buzzer` subclasses overriding
  `alarm()`/`toggle()`, `super()` and `isinstance` (150 words).
- `examples/lists.py` — a 4-LED sequence from a list of patterns
  with `range(len(patterns))` and a variable index (93 words).
- `examples/strings.py` — fixed-size strings: a simulated
  `"on "`/`"off"` command compared whole and walking `"hello!"`
  character by character (215 words).
- `examples/u16.py` — 16-bit integers: potentiometer on RA0 with
  `read_u16()` and a 512 threshold, a sample counter to 1000 with a
  heartbeat on RB1 (163 words).
- `examples/uart.py` — serial console at 9600 baud: greeting,
  ADC value printed every second, `"on"`/`"off"` commands received
  over UART lighting the LED on RB0 (650 words).
- `examples/operators.py` — operators: potentiometer on RA0 to a
  percentage with `*`/`//`, remainder with `%`, a 4-LED bar built
  with `<<` and read out with `>>`/`&`, printed over UART
  (614 words).
- `examples/sugar.py` — the three syntax sugars together: a
  `Sensor` class whose `percent` property scales the ADC
  `read_u16()`, an `offset` property with a setter, a constructor
  default (`scale=100`), a `report(times=1, wait=500)` function
  called as `report(wait=250)` and `print(f"level: {sensor.percent}%")`
  (439 words).
- `examples/libraries/main.py` — imports: a local `utilities.py`
  library next to main plus the standard `lib/leds.py`, module
  constants and an unused function excluded (100 words). Compile
  with `micropyc examples/libraries/main.py`.

## The IDE

There is also a local IDE shell (**micropyc-ide**), with no
dependencies and no internet: a second binary that serves an editor
page from your own machine.

```sh
cargo run --bin micropyc-ide
```

And you open <http://127.0.0.1:7878> in the browser. On startup it
prints `micropyc IDE ready at http://127.0.0.1:7878`; if the port is
already taken, it says so with a clear error. To stop it, `Ctrl+C`
in the terminal.

What the page brings (an Arduino IDE 2.x style layout: top toolbar
with round Verify/Upload buttons and a board selector, an icon
activity bar with Sketchbook / Examples / Library Manager panels, an
editor tab, a bottom Output panel and a teal status bar; dark theme,
everything embedded in the binary, no CDN):

- An editor with line numbers and Python syntax highlighting:
  keywords (`def`, `while`, `Pin`, `ADC`, `PWM`, `UART`, `print`,
  `time`...), strings,
  `#` comments, numbers and `RB0`–`RD7` pins. `Tab` inserts 4
  spaces.
- An example selector: blink, button, counter, sequence, for,
  functions, search, sensor, motor, classes, inheritance, lists,
  strings, u16, uart, operators and sugar, all `.py`. On open it starts with `blink.py`. Examples are
  read-only starting points: when loaded, the file shows as
  "blink.py (example)" and **Save** asks you for a name, to save your
  copy without touching the example.
- **Verify** (the round ✓ button, or `Ctrl+Enter`) compiles the
  Python code. The bottom panel logs Arduino-style messages in its
  **Output** tab ("Sketch uses 25 words (0%) of program storage
  space. Maximum is 8192 words.") and shows the `.asm` and the
  `.hex` in their own tabs. If there is an error, it shows it with
  its line number and takes you to that line in the editor; clicking
  the error banner jumps there again. The board selector reads
  **PIC16F877A** and the port selector stays disabled on purpose:
  micropyc does not flash hardware, so there is no port to pick.
- **Files in `projects/`**: your programs are saved in the
  `projects/` folder next to where the server runs (it is created by
  itself on startup). **New** clears the editor with a Python
  template, **Save** (or `Ctrl+S`) writes the file there — if it is
  "untitled" or an example, it first asks for the name (suggesting
  `program.py`) —, **Save as** always asks for a name, and the
  **Files** list with the **Open** button loads any `.py` from the
  folder. The current name shows in the top bar, with a ● when there
  are unsaved changes; opening another file, loading an example or
  pressing **New** with pending changes asks for confirmation before
  discarding them. Names can only carry letters, numbers, `.`, `_`
  and `-`, and must end in `.py`: no paths, so no file leaves
  `projects/`.
- **Upload** (the round ↑ button): it downloads the last compiled
  HEX as `program.hex`, for your programmer (see the hardware
  status note above). The toolbar search box filters the Examples
  panel, and the Library Manager panel can insert `import leds`
  into the sketch.

Underneath it is hand-rolled HTTP/1.1 over `std::net::TcpListener`
(`src/bin/micropyc-ide.rs`; the page lives in `assets/ide.html` and
is embedded with `include_str!`): `GET /` serves the editor,
`POST /compile` receives the source code and answers JSON,
`GET /files` lists the `.py` files in `projects/`, and
`GET`/`POST /file?name=x.py` reads and writes a program in that
folder (with the name strictly validated). It handles one request at
a time, which is plenty for a single local user.

## Details worth looking at in the code

- **`src/python.rs`** — the Python frontend: a lexer that produces
  `INDENT`/`DEDENT`/`NEWLINE` tokens like CPython's (blank and
  comment lines do not affect indentation, and inside parentheses a
  line can be split), a recursive-descent parser with Python
  precedence, and a semantic translation to the AST: `led.value(x)`
  becomes an `if`, `x * 3` becomes repeated additions,
  `time.sleep_ms(x)` becomes a hidden `for`, and everything that
  does not fit on the PIC is an error with a line number and an
  explanation, not silence. The module system also lives there
  (recursive import loading, module-qualified names, pruning of
  unreachable library functions) and the class desugaring (static
  instances to variables and per-instance functions).
- **`src/asm.rs`** — the instruction encoding table (MOVLW, BSF,
  DECFSZ, GOTO...) and a two-pass assembler that resolves labels to
  addresses.
- **`src/codegen.rs`** — how an expression is evaluated in the W
  register using temporaries, and how comparisons reduce to a
  subtraction (`SUBWF`) plus checking the Z and C flags of STATUS.
  There it is explained why `a < b` is "there was a borrow" (C = 0).
- **Pin direction** switches banks: the TRISx registers are in bank
  1 (`0x86`/`0x87`/`0x88`), so the generated code sets
  `STATUS.RP0`, touches TRISx and clears RP0. The instruction carries
  the same 7-bit `f` as PORTx; only the bank changes.
- **`for`** stores the limit in a dedicated slot per nesting level
  (`__for_limit0` at `0x72`, etc.), outside the reach of expression
  temporaries, so the body never steps on it.
- **Functions and call levels**: a call can happen with a value
  parked in a temporary, a comparison half done or a `for` in
  progress, and the called function needs its own workspace. That is
  why temporaries, `__cmp` and `for` limits are assigned per *call
  level*: the main code is level 0 and each function sits one level
  above its deepest caller. Since recursion is forbidden, no active
  frame shares a level with its caller and nothing gets stepped on.
- **Configuration word** `0x3E32` at `0x2007`: HS oscillator,
  watchdog off, LVP off, code protection off. The bit-by-bit
  breakdown is in `src/lib.rs`.

## Current limits

- **It is not MicroPython**: there is no interpreter or REPL on the
  PIC, nor dicts or floats (except in `time.sleep`). `print` and
  UART exist, but fixed: one USART on RC6/RC7, 8N1, baud fixed at
  compile time (9600/19200 at 4 MHz), no `readline()`. f-strings
  stream exact digits in `print`/`uart.write` and reserve the
  type's maximum digits (left-padded) when assigned to a fixed
  string; only the `d`/`x`/`X`/`b` specs above exist.
  It is
  a subset of Python shaped like MicroPython that compiles to
  `.hex`. Classes are static templates with single inheritance
  (no multiple inheritance, no inheriting from `Pin`/`ADC`/`PWM`/
  `UART`), no dynamic objects or objects as parameters/return,
  instances only at the top level. Lists/tuples/strings are fixed-size (no `append` or
  growing `+=`), are not passed as parameters or returned, and a
  variable index is not checked at runtime. Strings have no runtime
  runtime methods; `upper`/`lower` only fold on literals.
  `@property` getters/setters exist; `@staticmethod`,
  `@classmethod` and every other decorator do not. Default
  arguments are compile-time constants and there is no
  `*args`/`**kwargs`.
- Unsigned `u8` and `u16` integers (no `u32` or floats); digital
  only on ports B, C and D (A/E are the ADC inputs, with the PCFG
  caveat above) and no interrupts. The ADC returns 0–255 with
  `read()` and 0–1023 with `read_u16()`; its reference is always
  VDD/VSS, with no external reference voltage. Lists/tuples hold
  `u8` elements, not `u16`. `for` loops nest up to 8 `u8` levels in
  the main code and 4 inside a function (each `u16` level takes two
  limit slots).
- `**` only with a literal exponent 0–8; `/` (float division)
  rejected in favour of `//`; division by zero at runtime
  saturates the quotient and keeps the dividend as remainder.
  Multiply/divide reserve an 8-byte scratch block in bank 0.
  `and`/`or` only in conditions, not as a value, and no ternary
  `a if cond else b`. No recursion.
- Watch the hardware stack: the 16F877A stores only 8 return
  addresses, and the delay already uses one level, so very deep call
  chains are your responsibility.
- Variables still have flat scope (see above): only parameters are
  private to each function.
- The delay is **approximate** (4 MHz crystal assumed, ~1.004 ms per
  requested ms, not counting the CALL).
- There is room for 64 bytes in bank 0 between variables, parameters
  and per-call-level work blocks.
- The program must fit in page 0 (2048 words); there is no page
  handling yet.
- Writing a pin uses `BSF`/`BCF` on the port, which on the 16F877A
  is read-modify-write: with heavy loads on several pins it can give
  surprises; it is a classic of this chip.

## Suggested next exercises

1. ~~**UART / `print` over serial**~~ — done on 2026-12-25:
   `UART(1, baudrate=9600)` on RC6/RC7, `print` with decimal
   conversion, `write`/`writechar`/`any`/`readchar`, and the
   `uart.py` example (commands over serial).
2. ~~**Full multiplication** `x * y`~~ — done on 2026-12-25, with
   the whole operator set: `__mul16`/`__div16` shift subroutines
   for `*`, `//` and `%`, bitwise `& | ^ ~`, shifts `<< >>`,
   `**` with a small literal exponent and chained comparisons
   (the `operators.py` example).
3. **50 Hz servo**: a software pulse or with Timer1, since
   Timer2/PWM does not go below ~244 Hz.
4. ~~**Name** the project and the IDE~~ — done on 2026-12-24:
   **micropyc** and **micropyc-ide**.
5. ~~**`break`/`continue` and `and`/`or`**~~ — done on 2026-12-24:
   real short-circuit in the generated code and `continue` in `for`
   incrementing the counter before re-evaluating.
6. ~~**ADC**: read analog sensors~~ — done on 2026-12-24:
   `ADC(Pin("RA0"))`, `read()` from 0 to 255, one-time setup with
   PCFG according to the channels used and the `sensor.py` example.
7. ~~**PWM**: DC motor speed with the CCP module~~ — done on
   2026-12-24: `PWM(Pin("RC2"), freq=1000)`, literal `duty_u16` at
   10 bits, variable `duty_u8` scaled by a subroutine, two channels
   sharing Timer2 and the `motor.py` example (ADC → PWM).
8. ~~**Imports, libraries and classes**~~ — done on 2026-12-25:
   own modules and packages with aliases and `import *`, a standard
   library in `lib/` (embedded for the IDE), pruning of unused code,
   and classes with static instances and Pin/ADC/PWM/UART fields.
9. ~~**Fixed-size lists and tuples**~~ — done on 2026-12-25:
   literals, literal/variable/negative index with FSR/INDF, `len()`,
   `for x in data:`, unpacking, alias/copy, class fields and lists
   in libraries; `lists.py` example.
10. ~~**Fixed-size strings**~~ — done on 2026-12-25: literals with
    escapes, `len`/index/`for` over codes, `==`/`!=` character by
    character, concatenation and repetition of known length,
    `ord`/`chr`, `upper`/`lower` on literals, class fields and
    module constants; `strings.py` example.
11. ~~**16-bit integers (`u16`)**~~ — done on 2026-12-25:
    declaration by a literal greater than 255, `u16(...)` and
    annotations, arithmetic with carry/borrow and wrapping,
    comparisons with promotion, explicit `u8(...)` conversion,
    `range(1000)`, `u16` parameters/return and class fields, module
    constants, 10-bit `read_u16()`, `duty_u16` with a variable and
    `sleep_ms` with a `u16`; `u16.py` example. No `u16` lists for
    now.
12. ~~**`@property`, f-strings and default arguments**~~ — done on
    2026-12-25: getters/setters read and written like fields
    (inherited, overridable per accessor), f-strings streaming
    exact digits in `print`/`uart.write` and left-padded to the
    type maximum in a fixed string, and defaults/keyword
    arguments on functions, methods and constructors; the
    `sugar.py` example combines all three.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
Copyright 2026 Jeffrey (Cyberghxst).
