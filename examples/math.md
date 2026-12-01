# Math in Markdown

**Inline dollars** · The Pythagorean theorem is $a^2 + b^2 = c^2$.

**Inline LaTeX** · The golden ratio is \(\phi = \frac{1+\sqrt{5}}{2}\).

**GitHub inline** · Euler's identity is $`e^{i\pi}+1=0`$.

**Display dollars** · Gaussian integral

$$
\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}
$$

**Display LaTeX** · Rotation matrix

\[
R_\theta =
\begin{pmatrix}
\cos\theta & -\sin\theta \\
\sin\theta & \cos\theta
\end{pmatrix}
\]

**`math` fence** · Aligned equations

```math
\begin{aligned}
(x+1)^2 &= (x+1)(x+1) \\
        &= x^2 + 2x + 1
\end{aligned}
```

**`latex` fence** · A piecewise function

```latex
|x| = \begin{cases}
-x & x < 0 \\
 x & x \ge 0
\end{cases}
```

**`tex` fence** · A convergent series

```tex
\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}
```

**`katex` fence** · An annotated limit

```katex
\lim_{h\to 0} \underbrace{\frac{\sin h}{h}}_{\text{sinc}} = 1
```
