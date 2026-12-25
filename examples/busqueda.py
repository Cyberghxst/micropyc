# Espera el botón con límite de tiempo: break al presionarlo,
# continue salta el parpadeo en dos vueltas, and/or en condiciones
# (RB1 necesita resistencia pull-down: lee 1 al presionar)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
boton = Pin("RB1", Pin.IN)
alarma = Pin("RB2", Pin.OUT)

# Hasta 100 vueltas de 50 ms (5 s) esperando el botón. El and
# ignora las primeras 2 vueltas (antirrebote al arrancar) y el
# or enciende la alarma a mitad de la espera sin parpadear.
encontrado = 0
for i in range(100):
    if boton.value() and i > 2:
        encontrado = 1
        break
    if i == 50 or i == 51:
        alarma.on()
        continue
    led.toggle()
    time.sleep_ms(50)

if encontrado:
    led.on()
    alarma.off()
else:
    led.off()
    alarma.on()
