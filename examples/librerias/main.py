# main.py - imports y librerías.
#
# Compila con:  micropyc examples/librerias/main.py
# (los imports se resuelven desde la carpeta de este archivo y
# desde lib/ del proyecto; todo termina en un solo main.hex)

import utilidades
from utilidades import ESPERA
import leds

# La librería estándar lib/leds.py configura RB0/RB1 sola.
leds.parpadear(3)

while True:
    utilidades.pulso()
    if utilidades.cuenta >= 10:
        leds.alternar(2)
        utilidades.cuenta = 0
    # ESPERA es la constante de utilidades, ya sustituida.
    leds.led_verde.on()
    leds.led_verde.off()
